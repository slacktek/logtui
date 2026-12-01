mod app;
mod browser;
mod config;
mod discover;
mod model;
mod tail;
mod ui;

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::Duration;

use clap::Parser;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event};

use app::App;
use config::Config;
use tail::TailEvent;

/// Follow several log files in one terminal window, with a live filter.
///
/// Files you add with `+` or in the file browser (`b`) are saved in logtui.conf,
/// next to the binary, and come back on the next start.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Log files to follow. Only kept for this run unless you pass --save.
    files: Vec<PathBuf>,

    /// Lines to load from the end of each file at start
    #[arg(short = 'n', long, default_value_t = 200)]
    lines: usize,

    /// Max lines kept in memory, oldest dropped first
    #[arg(long, default_value_t = 100_000)]
    buffer: usize,

    /// Start with this filter
    #[arg(short, long)]
    filter: Option<String>,

    /// Also follow every readable log file under /var/log (not saved)
    #[arg(long)]
    system: bool,

    /// Save the files given on the command line in the config file
    #[arg(long)]
    save: bool,

    /// Config file to use instead of logtui.conf next to the binary
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
}

fn main() -> io::Result<()> {
    let args = Args::parse();
    let (tx, rx) = sync_channel(100_000);

    let config_path = args.config.unwrap_or_else(config::default_path);
    let (config, warning) = Config::load(config_path);
    let mut app = App::new(args.buffer, args.lines, tx, config);
    app.message = warning;

    app.load_saved_sources();
    let summary = app.add_files(args.files, args.save);
    if let Some(error) = summary.save_error {
        app.message = Some(error);
    }
    if let Some(pattern) = args.filter {
        app.filter.pattern = pattern;
        app.filter.recompile();
    }
    if args.system {
        app.load_system_logs();
    }

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app, rx);
    ratatui::restore();
    result
}

fn run(terminal: &mut DefaultTerminal, app: &mut App, rx: Receiver<TailEvent>) -> io::Result<()> {
    let mut dirty = true;
    while !app.should_quit {
        if !app.paused {
            let mut n = 0;
            while n < 20_000 {
                match rx.try_recv() {
                    Ok(ev) => {
                        app.ingest(ev);
                        n += 1;
                    }
                    Err(_) => break,
                }
            }
            dirty |= n > 0;
        }
        if dirty {
            terminal.draw(|f| ui::draw(f, app))?;
            dirty = false;
        }
        if event::poll(Duration::from_millis(50))? {
            loop {
                if let Event::Key(key) = event::read()? {
                    app.on_key(key);
                }
                dirty = true;
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
    }
    Ok(())
}
