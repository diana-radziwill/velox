//! Windows Guest Agent: диагностический режим и системная служба.

#[cfg(windows)]
mod service;
#[cfg(any(windows, test))]
mod session;
#[cfg(windows)]
mod transport;

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Console,
    Service,
    Worker,
}

/// Разбирает только известные режимы запуска агента.
#[cfg(any(windows, test))]
fn mode(args: &[String]) -> Option<Mode> {
    match args {
        [] => Some(Mode::Console),
        [arg] if arg == "--service" => Some(Mode::Service),
        [arg] if arg == "--worker" => Some(Mode::Worker),
        _ => None,
    }
}

#[cfg(windows)]
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match mode(&args) {
        Some(Mode::Console) => transport::run(false),
        Some(Mode::Worker) => transport::run(true),
        Some(Mode::Service) => {
            if let Err(error) = service::dispatch() {
                eprintln!("Windows service failed: {error}");
                std::process::exit(1);
            }
        }
        None => {
            eprintln!("Usage: velox-guest-agent [--service]");
            std::process::exit(2);
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Velox Guest Agent запускается внутри Windows");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_explicit_modes() {
        assert_eq!(mode(&[]), Some(Mode::Console));
        assert_eq!(mode(&["--service".into()]), Some(Mode::Service));
        assert_eq!(mode(&["--worker".into()]), Some(Mode::Worker));
        assert_eq!(mode(&["--unknown".into()]), None);
        assert_eq!(mode(&["--service".into(), "--worker".into()]), None);
    }
}
