mod daemon;
mod inspect;
mod ui;

use std::env;
use std::process;
use std::time::Instant;

use ui::{Spinner, StreamRenderer};

struct CliArgs {
    target: Vec<String>,
    model: String,
    plain: bool,
    force_color: bool,
    cold: bool,
    stop: bool,
    status: bool,
    verbose: bool,
    help: bool,
    is_daemon: bool,
}

fn default_model() -> String {
    env::var("WHTS_MODEL").unwrap_or_else(|_| "gemini-helium-low".to_string())
}

fn parse_args() -> Result<CliArgs, String> {
    let mut res = CliArgs {
        target: Vec::new(),
        model: default_model(),
        plain: false,
        force_color: false,
        cold: false,
        stop: false,
        status: false,
        verbose: false,
        help: false,
        is_daemon: false,
    };

    let mut it = env::args().skip(1);
    let mut positional_only = false;

    while let Some(arg) = it.next() {
        if positional_only {
            res.target.push(arg);
            continue;
        }
        match arg.as_str() {
            "--" => positional_only = true,
            "-h" | "--help" => res.help = true,
            "-p" | "--plain" => res.plain = true,
            "--color" => res.force_color = true,
            "--cold" => res.cold = true,
            "--stop" => res.stop = true,
            "--status" => res.status = true,
            "-v" | "--verbose" => res.verbose = true,
            "--_daemon" => res.is_daemon = true,
            "-m" | "--model" => {
                let val = it
                    .next()
                    .ok_or_else(|| "опция --model требует аргумент".to_string())?;
                res.model = val;
            }
            s if s.starts_with("--model=") => {
                res.model = s["--model=".len()..].to_string();
            }
            s if s.starts_with('-') && s.len() > 1 && res.target.is_empty() => {
                return Err(format!("неизвестная опция: {s} (см. whts --help)"));
            }
            _ => res.target.push(arg),
        }
    }

    Ok(res)
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("whts: {e}");
            process::exit(2);
        }
    };

    if args.is_daemon {
        process::exit(daemon::run_daemon(args.model));
    }

    let is_tty = ui::stdout_is_tty();
    let no_color = env::var_os("NO_COLOR").is_some();
    let pretty = if args.plain {
        false
    } else if args.force_color {
        true
    } else {
        is_tty && !no_color
    };

    if args.help {
        ui::print_help(pretty, &default_model());
        return;
    }

    if args.stop {
        ui::print_stopped(pretty, daemon::stop_daemon());
        return;
    }

    if args.status {
        let info = daemon::ping_daemon().map(|p| (p.pid, p.model, p.turns));
        ui::print_status(pretty, info);
        return;
    }

    let t0 = Instant::now();
    let insp = inspect::build_inspection(&args.target);

    if args.verbose {
        let snap_ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!("--- snapshot ({snap_ms:.2}ms) ---\n{}\n---", insp.snapshot);
    }

    let mut renderer = StreamRenderer::new(pretty);
    renderer.print_header(&insp.title, &insp.meta, insp.kind);

    let mut spinner = Spinner::start(pretty && is_tty, insp.kind.accent());

    let mut stream_chunk = |delta: &str| {
        spinner.stop();
        renderer.push(delta);
    };

    let result = if !args.cold && daemon::ensure_daemon(&args.model) {
        match daemon::query_daemon(&insp.prompt, &mut stream_chunk) {
            Ok(()) => Ok(()),
            Err(e) => {
                if args.verbose {
                    eprintln!("[daemon fallback: {e}]");
                }
                daemon::query_direct(&insp.prompt, &args.model, &mut stream_chunk)
            }
        }
    } else {
        daemon::query_direct(&insp.prompt, &args.model, &mut stream_chunk)
    };

    spinner.stop();

    match result {
        Ok(()) => {
            renderer.finish(t0.elapsed().as_secs_f64(), &args.model);
        }
        Err(e) => {
            renderer.print_error(&e);
            process::exit(1);
        }
    }
}
