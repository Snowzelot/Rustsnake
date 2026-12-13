use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::{self, Stdout, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, queue,
    style::{Color, Print, ResetColor, SetForegroundColor},
    terminal::{self, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};

/// Playfield size in cells. Each cell is drawn 2 characters wide so it looks square.
const W: i16 = 30;
const H: i16 = 20;

/// Bonus star: how many ticks it stays and how many points it is worth.
const BONUS_LIFETIME: u32 = 40;
const BONUS_POINTS: u32 = 3;

/// Rounds needed to win a best-of-3 match.
const ROUNDS_TO_WIN: u32 = 2;

/// 3 modes x 3 speeds x bonus on/off.
const N_HIGHS: usize = 18;

type Pos = (i16, i16);

/// ASCII-art logo, split into the "Rust" and "Snake" halves so they can get different colors.
const LOGO_W: u16 = 57;
const LOGO: [(&str, &str); 5] = [
    (r" ____               _   ", r" ____                 _          "),
    (r"|  _ \  _   _  ___ | |_ ", r"/ ___|  _ __    __ _ | | __  ___ "),
    (r"| |_) || | | |/ __|| __|", r"\___ \ | '_ \  / _` || |/ / / _ \"),
    (r"|  _ < | |_| |\__ \| |_ ", r" ___) || | | || (_| ||   < |  __/"),
    (r"|_| \_\ \__,_||___/ \__|", r"|____/ |_| |_| \__,_||_|\_\ \___|"),
];

// ───────────────────────────── basic types ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    Up,
    Down,
    Left,
    Right,
}

impl Dir {
    fn opposite(self) -> Dir {
        match self {
            Dir::Up => Dir::Down,
            Dir::Down => Dir::Up,
            Dir::Left => Dir::Right,
            Dir::Right => Dir::Left,
        }
    }

    fn delta(self) -> (i16, i16) {
        match self {
            Dir::Up => (0, -1),
            Dir::Down => (0, 1),
            Dir::Left => (-1, 0),
            Dir::Right => (1, 0),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Classic,
    Wrap,
    Obstacles,
}

impl Mode {
    const ALL: [Mode; 3] = [Mode::Classic, Mode::Wrap, Mode::Obstacles];

    fn name(self) -> &'static str {
        match self {
            Mode::Classic => "Classic",
            Mode::Wrap => "Wrap-around",
            Mode::Obstacles => "Obstacles",
        }
    }

    fn desc(self) -> &'static str {
        match self {
            Mode::Classic => "Hitting the outer wall is deadly.",
            Mode::Wrap => "No walls: you come out on the other side.",
            Mode::Obstacles => "Walls inside the arena block your way.",
        }
    }

    fn index(self) -> usize {
        match self {
            Mode::Classic => 0,
            Mode::Wrap => 1,
            Mode::Obstacles => 2,
        }
    }

    fn cycle(self, d: i32) -> Mode {
        let i = (self.index() as i32 + d).rem_euclid(3) as usize;
        Mode::ALL[i]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Speed {
    Slow,
    Normal,
    Fast,
}

impl Speed {
    const ALL: [Speed; 3] = [Speed::Slow, Speed::Normal, Speed::Fast];

    fn name(self) -> &'static str {
        match self {
            Speed::Slow => "Slow",
            Speed::Normal => "Normal",
            Speed::Fast => "Fast",
        }
    }

    fn index(self) -> usize {
        match self {
            Speed::Slow => 0,
            Speed::Normal => 1,
            Speed::Fast => 2,
        }
    }

    fn cycle(self, d: i32) -> Speed {
        let i = (self.index() as i32 + d).rem_euclid(3) as usize;
        Speed::ALL[i]
    }

    /// Milliseconds per tick at the start.
    fn start_ms(self) -> u64 {
        match self {
            Speed::Slow => 190,
            Speed::Normal => 140,
            Speed::Fast => 100,
        }
    }

    /// Fastest the game can get as your score grows.
    fn min_ms(self) -> u64 {
        match self {
            Speed::Slow => 80,
            Speed::Normal => 55,
            Speed::Fast => 40,
        }
    }
}

#[derive(Clone, Copy)]
struct Config {
    players: u8, // 1 or 2
    mode: Mode,
    speed: Speed,
    bonus: bool, // bonus stars on/off
    bo3: bool,   // best-of-3 (two players only)
}

impl Config {
    fn best_of_3(&self) -> bool {
        self.players == 2 && self.bo3
    }

    /// Index into the saved high-score table.
    fn high_key(&self) -> usize {
        (self.mode.index() * 3 + self.speed.index()) * 2 + self.bonus as usize
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Died,
    Won,
    Draw,
    PlayerWins(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ready,
    Running,
    Paused,
    Over(Outcome),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Menu,
    Playing,
}

/// Tiny xorshift RNG so we don't need any extra dependency.
struct Rng(u64);

impl Rng {
    fn new() -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E3779B97F4A7C15);
        Rng(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

// ───────────────────────────── high scores ─────────────────────────────

fn highs_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(base.join("rustsnake").join("highscores"))
}

fn load_highs() -> [u32; N_HIGHS] {
    let mut highs = [0u32; N_HIGHS];
    if let Some(path) = highs_path() {
        if let Ok(text) = fs::read_to_string(path) {
            for (i, v) in text.split_whitespace().take(N_HIGHS).enumerate() {
                highs[i] = v.parse().unwrap_or(0);
            }
        }
    }
    highs
}

fn save_highs(highs: &[u32; N_HIGHS]) {
    if let Some(path) = highs_path() {
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let text: Vec<String> = highs.iter().map(|v| v.to_string()).collect();
        let _ = fs::write(path, text.join(" ") + "\n");
    }
}

// ───────────────────────────── game logic ─────────────────────────────

struct Snake {
    body: VecDeque<Pos>, // front = head
    dir: Dir,
    queued: VecDeque<Dir>,
    alive: bool,
    score: u32,
}

impl Snake {
    fn new(head: Pos, dir: Dir) -> Self {
        let (dx, dy) = dir.delta();
        let body: VecDeque<Pos> = (0..3).map(|i| (head.0 - dx * i, head.1 - dy * i)).collect();
        Snake {
            body,
            dir,
            queued: VecDeque::new(),
            alive: true,
            score: 0,
        }
    }

    fn turn(&mut self, d: Dir) {
        // Compare against the last queued direction so quick double-taps work
        // but a 180° reversal into yourself is impossible.
        let last = self.queued.back().copied().unwrap_or(self.dir);
        if d != last && d != last.opposite() && self.queued.len() < 2 {
            self.queued.push_back(d);
        }
    }
}

struct Game {
    cfg: Config,
    snakes: Vec<Snake>,
    walls: HashSet<Pos>,
    food: Pos,
    bonus: Option<(Pos, u32)>, // position, ticks left
    state: State,
    high: u32,
    wins: [u32; 2], // round wins in a best-of-3 match
    rng: Rng,
}

impl Game {
    fn new(cfg: Config, high: u32, wins: [u32; 2]) -> Self {
        let snakes = if cfg.players == 1 {
            vec![Snake::new((W / 2, H / 2), Dir::Right)]
        } else {
            vec![
                Snake::new((6, H / 4), Dir::Right),
                Snake::new((W - 7, H * 3 / 4), Dir::Left),
            ]
        };
        let mut g = Game {
            cfg,
            snakes,
            walls: HashSet::new(),
            food: (0, 0),
            bonus: None,
            state: State::Ready,
            high,
            wins,
            rng: Rng::new(),
        };
        if cfg.mode == Mode::Obstacles {
            g.make_walls();
        }
        g.place_food();
        g
    }

    fn match_winner(&self) -> Option<usize> {
        if self.cfg.best_of_3() {
            (0..2).find(|&i| self.wins[i] >= ROUNDS_TO_WIN)
        } else {
            None
        }
    }

    fn finish(&mut self, outcome: Outcome) {
        self.state = State::Over(outcome);
        if let Outcome::PlayerWins(i) = outcome {
            self.wins[i] += 1;
        }
    }

    /// Scatter short wall segments, keeping the start areas clear.
    fn make_walls(&mut self) {
        let starts: Vec<Pos> = self.snakes.iter().map(|s| s.body[0]).collect();
        for _ in 0..9 {
            let x = (self.rng.next_u64() % W as u64) as i16;
            let y = (self.rng.next_u64() % H as u64) as i16;
            let len = 2 + (self.rng.next_u64() % 4) as i16;
            let horizontal = self.rng.next_u64() % 2 == 0;
            for k in 0..len {
                let p = if horizontal { (x + k, y) } else { (x, y + k) };
                if p.0 >= W || p.1 >= H {
                    break;
                }
                let near_start = starts
                    .iter()
                    .any(|s| (s.1 - p.1).abs() <= 1 && (s.0 - p.0).abs() <= 9);
                if !near_start {
                    self.walls.insert(p);
                }
            }
        }
    }

    /// Cells with no wall, no snake and no bonus star on them.
    fn free_cells(&self) -> Vec<Pos> {
        (0..H)
            .flat_map(|y| (0..W).map(move |x| (x, y)))
            .filter(|p| {
                !self.walls.contains(p)
                    && !self.snakes.iter().any(|s| s.body.contains(p))
                    && self.bonus.map(|(b, _)| b) != Some(*p)
            })
            .collect()
    }

    fn place_food(&mut self) {
        let free = self.free_cells();
        if free.is_empty() {
            let outcome = if self.snakes.len() == 1 {
                Outcome::Won
            } else {
                let (a, b) = (self.snakes[0].score, self.snakes[1].score);
                if a > b {
                    Outcome::PlayerWins(0)
                } else if b > a {
                    Outcome::PlayerWins(1)
                } else {
                    Outcome::Draw
                }
            };
            self.finish(outcome);
            return;
        }
        let idx = (self.rng.next_u64() % free.len() as u64) as usize;
        self.food = free[idx];
    }

    fn place_bonus(&mut self) {
        let food = self.food;
        let free: Vec<Pos> = self.free_cells().into_iter().filter(|&p| p != food).collect();
        if free.is_empty() {
            return;
        }
        let idx = (self.rng.next_u64() % free.len() as u64) as usize;
        self.bonus = Some((free[idx], BONUS_LIFETIME));
    }

    fn tick_ms(&self) -> u64 {
        let best = self.snakes.iter().map(|s| s.score).max().unwrap_or(0);
        self.cfg
            .speed
            .start_ms()
            .saturating_sub(best as u64 * 4)
            .max(self.cfg.speed.min_ms())
    }

    fn step(&mut self) {
        if self.state != State::Running {
            return;
        }
        let n = self.snakes.len();
        let mode = self.cfg.mode;

        // 0) The bonus star slowly runs out.
        if let Some((p, left)) = self.bonus {
            self.bonus = if left <= 1 { None } else { Some((p, left - 1)) };
        }

        // 1) Work out where every snake wants to go.
        let mut news: Vec<Option<Pos>> = vec![None; n];
        let mut dead = vec![false; n];
        for i in 0..n {
            let s = &mut self.snakes[i];
            if let Some(d) = s.queued.pop_front() {
                s.dir = d;
            }
            let (dx, dy) = s.dir.delta();
            let (mut x, mut y) = (s.body[0].0 + dx, s.body[0].1 + dy);
            if mode == Mode::Wrap {
                x = x.rem_euclid(W);
                y = y.rem_euclid(H);
            } else if x < 0 || x >= W || y < 0 || y >= H {
                dead[i] = true;
                continue;
            }
            news[i] = Some((x, y));
        }

        // 2) Tails move out of the way unless the snake is eating.
        let bonus_pos = self.bonus.map(|(p, _)| p);
        let mut eating = vec![false; n];
        let mut gain = vec![0u32; n];
        for i in 0..n {
            if let Some(nh) = news[i] {
                if nh == self.food {
                    eating[i] = true;
                    gain[i] = 1;
                } else if bonus_pos == Some(nh) {
                    eating[i] = true;
                    gain[i] = BONUS_POINTS;
                }
                if !eating[i] {
                    self.snakes[i].body.pop_back();
                }
            }
        }

        // 3) Collisions: inner walls, any snake body (incl. own), head-on.
        for i in 0..n {
            if let Some(nh) = news[i] {
                let hit_wall = self.walls.contains(&nh);
                let hit_body = self.snakes.iter().any(|s| s.body.contains(&nh));
                let head_on = (0..n).any(|j| j != i && news[j] == Some(nh));
                if hit_wall || hit_body || head_on {
                    dead[i] = true;
                }
            }
        }

        // 4) Apply the moves.
        let mut ate_food = false;
        let mut ate_bonus = false;
        for i in 0..n {
            if dead[i] {
                self.snakes[i].alive = false;
                continue;
            }
            if let Some(nh) = news[i] {
                self.snakes[i].body.push_front(nh);
                if eating[i] {
                    self.snakes[i].score += gain[i];
                    if gain[i] == 1 {
                        ate_food = true;
                    } else {
                        ate_bonus = true;
                    }
                }
            }
        }
        if ate_bonus {
            self.bonus = None;
        }

        if n == 1 {
            self.high = self.high.max(self.snakes[0].score);
        }

        // 5) Decide whether the round is over.
        let alive: Vec<usize> = (0..n).filter(|&i| self.snakes[i].alive).collect();
        if n == 1 {
            if alive.is_empty() {
                self.finish(Outcome::Died);
            }
        } else {
            match alive.len() {
                0 => self.finish(Outcome::Draw),
                1 => self.finish(Outcome::PlayerWins(alive[0])),
                _ => {}
            }
        }

        // 6) New food, and sometimes a bonus star.
        if ate_food && self.state == State::Running {
            self.place_food();
            if self.state == State::Running
                && self.cfg.bonus
                && self.bonus.is_none()
                && self.rng.next_u64() % 3 == 0
            {
                self.place_bonus();
            }
        }
    }
}

// ───────────────────────────── terminal ─────────────────────────────

/// Restores the terminal even if we panic or return early.
struct TermGuard;

impl TermGuard {
    fn new() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen, cursor::Hide)?;
        Ok(TermGuard)
    }
}

impl Drop for TermGuard {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), cursor::Show, LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

const MENU_ITEMS: usize = 7; // players, mode, speed, bonus, rounds, start, quit
const SEL_START: usize = 5;
const SEL_QUIT: usize = 6;

fn render_menu(out: &mut Stdout, cfg: &Config, sel: usize) -> io::Result<()> {
    let (tw, th) = terminal::size()?;
    let mk = |i: usize| if sel == i { "▶ " } else { "  " };

    let controls = if cfg.players == 1 {
        "Move: arrow keys / WASD / hjkl".to_string()
    } else {
        "P1: W A S D        P2: arrow keys".to_string()
    };

    // Use the big logo if the terminal is wide enough, else a plain title.
    let show_logo = tw > LOGO_W;
    let logo_h: u16 = if show_logo { LOGO.len() as u16 } else { 0 };

    // (text, color, centered?)
    let mut lines: Vec<(String, Color, bool)> = Vec::new();
    if !show_logo {
        lines.push(("RUST SNAKE".to_string(), Color::Green, true));
    }
    lines.push(("a terminal snake game".to_string(), Color::DarkGrey, true));
    lines.push((String::new(), Color::White, true));

    let rounds_line = if cfg.players == 2 {
        format!(
            "{}Rounds      ‹ {} ›",
            mk(4),
            if cfg.bo3 { "Best of 3" } else { "Single round" }
        )
    } else {
        format!("{}Rounds      (2 players only)", mk(4))
    };
    let items = [
        format!("{}Players     ‹ {} ›", mk(0), cfg.players),
        format!("{}Mode        ‹ {} ›", mk(1), cfg.mode.name()),
        format!("{}Speed       ‹ {} ›", mk(2), cfg.speed.name()),
        format!(
            "{}Bonus food  ‹ {} ›",
            mk(3),
            if cfg.bonus { "On" } else { "Off" }
        ),
        rounds_line,
        format!("{}Start", mk(SEL_START)),
        format!("{}Quit", mk(SEL_QUIT)),
    ];
    for (i, text) in items.into_iter().enumerate() {
        let color = if sel == i { Color::Yellow } else { Color::White };
        lines.push((text, color, false));
    }
    lines.push((String::new(), Color::White, true));
    lines.push((cfg.mode.desc().to_string(), Color::Cyan, true));
    lines.push((controls, Color::Cyan, true));
    lines.push((String::new(), Color::White, true));
    lines.push((
        "↑/↓ select   ←/→ change   Enter start   q quit".to_string(),
        Color::DarkGrey,
        true,
    ));

    let y0 = th.saturating_sub(lines.len() as u16 + logo_h) / 2;
    let block_x = tw.saturating_sub(34) / 2;

    if show_logo {
        let lx = (tw - LOGO_W) / 2;
        for (i, (rust, snake)) in LOGO.iter().enumerate() {
            let y = y0 + i as u16;
            if y >= th {
                break;
            }
            queue!(
                out,
                cursor::MoveTo(0, y),
                terminal::Clear(ClearType::CurrentLine),
                cursor::MoveTo(lx, y),
                SetForegroundColor(Color::DarkYellow),
                Print(rust),
                SetForegroundColor(Color::Green),
                Print(snake),
                ResetColor
            )?;
        }
    }

    for (i, (text, color, centered)) in lines.iter().enumerate() {
        let y = y0 + logo_h + i as u16;
        if y >= th {
            break;
        }
        let x = if *centered {
            tw.saturating_sub(text.chars().count() as u16) / 2
        } else {
            block_x
        };
        queue!(
            out,
            cursor::MoveTo(0, y),
            terminal::Clear(ClearType::CurrentLine),
            cursor::MoveTo(x, y),
            SetForegroundColor(*color),
            Print(text),
            ResetColor
        )?;
    }
    out.flush()
}

fn cell(g: &Game, p: Pos) -> (Color, &'static str) {
    for (i, s) in g.snakes.iter().enumerate() {
        if s.body[0] == p {
            let c = if !s.alive {
                Color::Red
            } else if i == 0 {
                Color::Yellow
            } else {
                Color::Magenta
            };
            return (c, "██");
        }
    }
    for (i, s) in g.snakes.iter().enumerate() {
        if s.body.contains(&p) {
            let c = if i == 0 { Color::Green } else { Color::DarkMagenta };
            return (c, "▓▓");
        }
    }
    if g.walls.contains(&p) {
        return (Color::Grey, "▒▒");
    }
    if let Some((bp, left)) = g.bonus {
        if bp == p {
            // Blink when the star is about to disappear.
            if left <= 10 && left % 2 == 0 {
                return (Color::DarkGrey, "★ ");
            }
            return (Color::Cyan, "★ ");
        }
    }
    if p == g.food {
        return (Color::Red, "● ");
    }
    (Color::DarkGrey, " ·")
}

fn footer(g: &Game) -> String {
    match g.state {
        State::Ready => {
            if g.snakes.len() == 1 {
                "Press a direction key or Space to start   Esc: menu".to_string()
            } else {
                "P1: WASD   P2: arrows   Space to start   Esc: menu".to_string()
            }
        }
        State::Running => "p: pause   Esc: menu   q: quit".to_string(),
        State::Paused => "PAUSED — p/Space to resume   Esc: menu".to_string(),
        State::Over(Outcome::Died) => "GAME OVER — r: restart   Esc: menu   q: quit".to_string(),
        State::Over(Outcome::Won) => "YOU WIN! — r: restart   Esc: menu   q: quit".to_string(),
        State::Over(Outcome::Draw) => {
            if g.cfg.best_of_3() {
                "DRAW — r: replay round   Esc: menu   q: quit".to_string()
            } else {
                "DRAW! — r: rematch   Esc: menu   q: quit".to_string()
            }
        }
        State::Over(Outcome::PlayerWins(i)) => {
            if let Some(m) = g.match_winner() {
                format!(
                    "PLAYER {} WINS THE MATCH {}-{}! — r: new match   Esc: menu",
                    m + 1,
                    g.wins[m],
                    g.wins[1 - m]
                )
            } else if g.cfg.best_of_3() {
                format!("PLAYER {} WINS THE ROUND — r: next round   Esc: menu", i + 1)
            } else {
                format!("PLAYER {} WINS! — r: rematch   Esc: menu   q: quit", i + 1)
            }
        }
    }
}

fn render_game(out: &mut Stdout, g: &Game) -> io::Result<()> {
    let (tw, th) = terminal::size()?;
    let frame_w = (W * 2 + 2) as u16;
    let frame_h = (H + 2) as u16;

    if tw < frame_w || th < frame_h + 2 {
        queue!(
            out,
            terminal::Clear(ClearType::All),
            cursor::MoveTo(0, 0),
            Print(format!("Terminal too small: need {}x{}", frame_w, frame_h + 2))
        )?;
        return out.flush();
    }

    let ox = (tw - frame_w) / 2;
    let oy = (th - (frame_h + 2)) / 2;

    // Status line
    queue!(out, cursor::MoveTo(0, oy), terminal::Clear(ClearType::CurrentLine))?;
    queue!(out, cursor::MoveTo(ox, oy))?;
    if g.snakes.len() == 1 {
        queue!(
            out,
            SetForegroundColor(Color::White),
            Print(format!(
                "Score: {}   High: {}   {} · {}",
                g.snakes[0].score,
                g.high,
                g.cfg.mode.name(),
                g.cfg.speed.name()
            ))
        )?;
    } else {
        queue!(
            out,
            SetForegroundColor(Color::Green),
            Print(format!("P1: {}", g.snakes[0].score)),
            SetForegroundColor(Color::Magenta),
            Print(format!("   P2: {}", g.snakes[1].score))
        )?;
        if g.cfg.best_of_3() {
            queue!(
                out,
                SetForegroundColor(Color::Yellow),
                Print(format!("   Wins: {}-{}", g.wins[0], g.wins[1]))
            )?;
        }
        queue!(
            out,
            SetForegroundColor(Color::Grey),
            Print(format!("   {}", g.cfg.mode.name()))
        )?;
    }
    queue!(out, ResetColor)?;

    // Wrap-around has no deadly border, so tint it differently.
    let border = if g.cfg.mode == Mode::Wrap {
        Color::DarkCyan
    } else {
        Color::DarkGrey
    };
    let top = format!("┌{}┐", "─".repeat((W * 2) as usize));
    let bottom = format!("└{}┘", "─".repeat((W * 2) as usize));
    queue!(
        out,
        cursor::MoveTo(ox, oy + 1),
        SetForegroundColor(border),
        Print(&top)
    )?;

    for y in 0..H {
        queue!(
            out,
            cursor::MoveTo(ox, oy + 2 + y as u16),
            SetForegroundColor(border),
            Print("│")
        )?;
        for x in 0..W {
            let (color, glyph) = cell(g, (x, y));
            queue!(out, SetForegroundColor(color), Print(glyph))?;
        }
        queue!(out, SetForegroundColor(border), Print("│"))?;
    }

    queue!(
        out,
        cursor::MoveTo(ox, oy + 2 + H as u16),
        SetForegroundColor(border),
        Print(&bottom),
        ResetColor
    )?;

    queue!(
        out,
        cursor::MoveTo(0, oy + 3 + H as u16),
        terminal::Clear(ClearType::CurrentLine),
        cursor::MoveTo(ox, oy + 3 + H as u16),
        Print(footer(g))
    )?;

    out.flush()
}

// ───────────────────────────── input ─────────────────────────────

/// Maps a key to (snake index, direction).
/// 1 player: arrows, WASD and hjkl all steer snake 0.
/// 2 players: WASD = P1, arrow keys = P2.
fn dir_for_key(code: KeyCode, players: u8) -> Option<(usize, Dir)> {
    if players == 1 {
        let d = match code {
            KeyCode::Up | KeyCode::Char('w') | KeyCode::Char('k') => Dir::Up,
            KeyCode::Down | KeyCode::Char('s') | KeyCode::Char('j') => Dir::Down,
            KeyCode::Left | KeyCode::Char('a') | KeyCode::Char('h') => Dir::Left,
            KeyCode::Right | KeyCode::Char('d') | KeyCode::Char('l') => Dir::Right,
            _ => return None,
        };
        Some((0, d))
    } else {
        match code {
            KeyCode::Char('w') => Some((0, Dir::Up)),
            KeyCode::Char('s') => Some((0, Dir::Down)),
            KeyCode::Char('a') => Some((0, Dir::Left)),
            KeyCode::Char('d') => Some((0, Dir::Right)),
            KeyCode::Up => Some((1, Dir::Up)),
            KeyCode::Down => Some((1, Dir::Down)),
            KeyCode::Left => Some((1, Dir::Left)),
            KeyCode::Right => Some((1, Dir::Right)),
            _ => None,
        }
    }
}

fn main() -> io::Result<()> {
    let _guard = TermGuard::new()?;
    let mut out = io::stdout();

    let mut cfg = Config {
        players: 1,
        mode: Mode::Classic,
        speed: Speed::Normal,
        bonus: true,
        bo3: true,
    };
    let mut sel: usize = SEL_START;
    let mut highs = load_highs(); // saved between runs
    let mut screen = Screen::Menu;
    let mut game = Game::new(cfg, 0, [0, 0]);
    let mut last_tick = Instant::now();

    execute!(out, terminal::Clear(ClearType::All))?;

    loop {
        match screen {
            Screen::Menu => render_menu(&mut out, &cfg, sel)?,
            Screen::Playing => render_game(&mut out, &game)?,
        }

        let tick = Duration::from_millis(game.tick_ms());
        let timeout = match screen {
            Screen::Playing => tick.saturating_sub(last_tick.elapsed()),
            Screen::Menu => Duration::from_millis(250),
        };

        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => {
                    if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c')
                    {
                        break;
                    }
                    let code = match k.code {
                        KeyCode::Char(c) => KeyCode::Char(c.to_ascii_lowercase()),
                        other => other,
                    };

                    match screen {
                        Screen::Menu => match code {
                            KeyCode::Char('q') | KeyCode::Esc => break,
                            KeyCode::Up | KeyCode::Char('w') | KeyCode::Char('k') => {
                                sel = (sel + MENU_ITEMS - 1) % MENU_ITEMS;
                            }
                            KeyCode::Down | KeyCode::Char('s') | KeyCode::Char('j') => {
                                sel = (sel + 1) % MENU_ITEMS;
                            }
                            KeyCode::Left | KeyCode::Char('a') | KeyCode::Char('h')
                            | KeyCode::Right | KeyCode::Char('d') | KeyCode::Char('l') => {
                                let d: i32 = match code {
                                    KeyCode::Left | KeyCode::Char('a') | KeyCode::Char('h') => -1,
                                    _ => 1,
                                };
                                match sel {
                                    0 => cfg.players = if cfg.players == 1 { 2 } else { 1 },
                                    1 => cfg.mode = cfg.mode.cycle(d),
                                    2 => cfg.speed = cfg.speed.cycle(d),
                                    3 => cfg.bonus = !cfg.bonus,
                                    4 => cfg.bo3 = !cfg.bo3,
                                    _ => {}
                                }
                            }
                            KeyCode::Enter | KeyCode::Char(' ') => {
                                if sel == SEL_QUIT {
                                    break;
                                }
                                game = Game::new(cfg, highs[cfg.high_key()], [0, 0]);
                                screen = Screen::Playing;
                                last_tick = Instant::now();
                                execute!(out, terminal::Clear(ClearType::All))?;
                            }
                            _ => {}
                        },
                        Screen::Playing => match code {
                            KeyCode::Char('q') => break,
                            KeyCode::Esc => {
                                screen = Screen::Menu;
                                execute!(out, terminal::Clear(ClearType::All))?;
                            }
                            KeyCode::Char('p') | KeyCode::Char(' ') => {
                                let st = game.state;
                                match st {
                                    State::Running => game.state = State::Paused,
                                    State::Paused | State::Ready => {
                                        game.state = State::Running;
                                        last_tick = Instant::now();
                                    }
                                    State::Over(_) => {}
                                }
                            }
                            KeyCode::Char('r') => {
                                if matches!(game.state, State::Over(_)) {
                                    let gc = game.cfg;
                                    // Keep the match score between rounds of a best-of-3.
                                    let wins = if gc.best_of_3() && game.match_winner().is_none() {
                                        game.wins
                                    } else {
                                        [0, 0]
                                    };
                                    game = Game::new(gc, highs[gc.high_key()], wins);
                                    last_tick = Instant::now();
                                }
                            }
                            other => {
                                if let Some((i, d)) = dir_for_key(other, game.cfg.players) {
                                    if game.state == State::Ready {
                                        game.state = State::Running;
                                        last_tick = Instant::now();
                                    }
                                    if game.state == State::Running {
                                        game.snakes[i].turn(d);
                                    }
                                }
                            }
                        },
                    }
                }
                Event::Resize(_, _) => {
                    execute!(out, terminal::Clear(ClearType::All))?;
                }
                _ => {}
            }
        }

        if screen == Screen::Playing && last_tick.elapsed() >= tick {
            game.step();
            if game.cfg.players == 1 {
                let key = game.cfg.high_key();
                if game.high > highs[key] {
                    highs[key] = game.high;
                    save_highs(&highs);
                }
            }
            last_tick = Instant::now();
        }
    }

    Ok(())
}
