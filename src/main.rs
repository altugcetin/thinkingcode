mod accounts;
mod app;
mod attach;
mod bus;
mod clipboard;
mod git;
mod harness;
mod import;
mod mcp;
mod model;
mod platform;
mod pricing;
mod store;
mod transfer;
mod ui;
mod update;
mod vault;

use std::io::{BufWriter, Stdout, stdout};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::cursor::{SetCursorStyle, Show};
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::style::Print;
use ratatui::crossterm::terminal::{
    self, BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use ratatui::crossterm::{execute, queue};
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use crate::app::{AMBIENT_FRAME, App, MOTION_FRAME, Pace, Suspend};
use crate::bus::{AppMsg, Bus};

type Term = Terminal<CrosstermBackend<BufWriter<Stdout>>>;

fn render(term: &mut Term, app: &mut App) -> Result<()> {
    queue!(term.backend_mut(), BeginSynchronizedUpdate)?;
    term.draw(|f| {
        ui::draw::draw(f, app);
        if !platform::truecolor() {
            platform::reduce_colors(f.buffer_mut());
        }
    })?;
    execute!(term.backend_mut(), EndSynchronizedUpdate)?;
    Ok(())
}

static KEYBOARD: AtomicBool = AtomicBool::new(false);

fn enter() -> Result<()> {
    terminal::enable_raw_mode()?;
    execute!(
        stdout(),
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        SetCursorStyle::SteadyBlock
    )?;
    let kbd = matches!(terminal::supports_keyboard_enhancement(), Ok(true));
    if kbd {
        execute!(
            stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
    }
    KEYBOARD.store(kbd, Ordering::SeqCst);
    Ok(())
}

fn leave() {
    if KEYBOARD.swap(false, Ordering::SeqCst) {
        let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(
        stdout(),
        DisableBracketedPaste,
        DisableMouseCapture,
        SetCursorStyle::DefaultUserShape,
        LeaveAlternateScreen,
        Show
    );
    let _ = terminal::disable_raw_mode();
}

fn read_events() -> Vec<Event> {
    let Ok(first) = event::read() else {
        return Vec::new();
    };
    let mut batch = vec![first];
    if !cfg!(windows) {
        return batch;
    }
    while matches!(batch.last(), Some(Event::Key(_)))
        && batch.len() < 1 << 16
        && matches!(event::poll(Duration::from_millis(4)), Ok(true))
    {
        match event::read() {
            Ok(ev) => batch.push(ev),
            Err(_) => break,
        }
    }
    platform::join_pasted_keys(batch)
}

struct Input {
    paused: Arc<AtomicBool>,
    idle: Arc<AtomicBool>,
}

impl Input {
    fn spawn(bus: Bus) -> Input {
        let paused = Arc::new(AtomicBool::new(false));
        let idle = Arc::new(AtomicBool::new(false));
        let (p, i) = (paused.clone(), idle.clone());
        std::thread::spawn(move || {
            loop {
                if p.load(Ordering::SeqCst) {
                    i.store(true, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(15));
                    continue;
                }
                match event::poll(Duration::from_millis(25)) {
                    Ok(true) => {
                        for ev in read_events() {
                            if bus.send(AppMsg::Term(ev)).is_err() {
                                return;
                            }
                        }
                    }
                    Ok(false) => {}
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        });
        Input { paused, idle }
    }

    async fn pause(&self) {
        self.idle.store(false, Ordering::SeqCst);
        self.paused.store(true, Ordering::SeqCst);
        for _ in 0..100 {
            if self.idle.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn resume(&self) {
        self.idle.store(false, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
    }
}

async fn suspend(term: &mut Term, app: &mut App, s: Suspend, input: &Input) -> Result<()> {
    input.pause().await;
    leave();
    println!(
        "\n  {}\n  ThinkingCode comes back when this finishes.\n",
        s.banner
    );
    let status = tokio::task::block_in_place(|| {
        let mut cmd = std::process::Command::new(&s.program);
        cmd.args(&s.args);
        for (k, v) in &s.env {
            cmd.env(k, v);
        }
        for k in &s.env_remove {
            cmd.env_remove(k);
        }
        if let Some(cwd) = &s.cwd {
            cmd.current_dir(cwd);
        }
        cmd.status()
    });
    if let Err(e) = &status {
        eprintln!("  could not run {}: {e}", s.program);
        tokio::time::sleep(Duration::from_millis(1800)).await;
    }
    enter()?;
    term.clear()?;
    input.resume();
    app.after_login(&s.account);
    Ok(())
}

async fn run(
    term: &mut Term,
    app: &mut App,
    rx: &mut mpsc::UnboundedReceiver<AppMsg>,
    input: &Input,
) -> Result<()> {
    let mut tick = tokio::time::interval(MOTION_FRAME);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut trace =
        std::env::var_os("THINKINGCODE_TRACE").and_then(|p| std::fs::File::create(p).ok());
    let origin = std::time::Instant::now();
    render(term, app)?;
    let mut drawn = std::time::Instant::now();
    loop {
        tokio::select! {
            m = rx.recv() => match m {
                Some(m) => {
                    let t = std::time::Instant::now();
                    let mut n = 1;
                    app.handle(m);
                    while let Ok(m) = rx.try_recv() {
                        app.handle(m);
                        n += 1;
                    }
                    if let Some(f) = trace.as_mut() {
                        use std::io::Write;
                        let _ = writeln!(f, "{:.1} msg {n} {:.2}", origin.elapsed().as_secs_f64() * 1000.0, t.elapsed().as_secs_f64() * 1000.0);
                    }
                }
                None => break,
            },
            _ = tick.tick() => {
                let t = std::time::Instant::now();
                let pace = app.on_tick();
                let ticked = t.elapsed();
                let ambient = pace == Pace::Ambient
                    && drawn.elapsed() + MOTION_FRAME / 2 >= AMBIENT_FRAME;
                if app.dirty || ambient {
                    let d = std::time::Instant::now();
                    render(term, app)?;
                    drawn = d;
                    app.dirty = false;
                    if let Some(f) = trace.as_mut() {
                        use std::io::Write;
                        let _ = writeln!(f, "{:.1} frame tick {:.2} render {:.2}", origin.elapsed().as_secs_f64() * 1000.0, ticked.as_secs_f64() * 1000.0, d.elapsed().as_secs_f64() * 1000.0);
                    }
                }
            }
        }
        if let Some(text) = app.osc52.take() {
            use base64::Engine;
            let data = base64::engine::general_purpose::STANDARD.encode(text);
            execute!(term.backend_mut(), Print(format!("\x1b]52;c;{data}\x07")))?;
        }
        if let Some(s) = app.suspend.take() {
            suspend(term, app, s, input).await?;
        }
        if app.quit {
            break;
        }
    }
    Ok(())
}

fn restart() -> Result<()> {
    let mut cmd = std::process::Command::new(platform::exe());
    cmd.args(std::env::args_os().skip(1));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec().into())
    }
    #[cfg(not(unix))]
    {
        let status = cmd.status()?;
        std::process::exit(status.code().unwrap_or(0));
    }
}

fn main() -> Result<()> {
    platform::exe();
    match std::env::args().nth(1).as_deref() {
        Some("mcp") => return mcp::serve(),
        Some("update") => std::process::exit(update::command()),
        Some("--version" | "-V") => {
            println!("thinkingcode {}", update::CURRENT);
            return Ok(());
        }
        _ => {}
    }
    update::sweep();
    let again = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(start())?;
    if again { restart() } else { Ok(()) }
}

async fn start() -> Result<bool> {
    let store = store::Store::open()?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        leave();
        prev(info);
    }));
    enter()?;
    let mut term = Terminal::new(CrosstermBackend::new(BufWriter::with_capacity(
        1 << 18,
        stdout(),
    )))?;
    term.clear()?;
    let input = Input::spawn(tx.clone());
    let mut app = App::new(store, tx);
    app.startup();
    let res = run(&mut term, &mut app, &mut rx, &input).await;
    leave();
    let again = app.restart;
    drop(app);
    res.map(|_| again)
}
