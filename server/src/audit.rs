//! Structured logging.
//!
//! Two rules are enforced here by construction:
//! * there is no API that takes a request body, an `Authorization` header, a
//!   private key, the admin token or the email pepper;
//! * every value that goes on a line is a scalar the caller has already chosen
//!   (the access log uses `email_hash`, never the raw address).
//!
//! Output goes to stdout in `key=value` form, one line per event, so journald,
//! Docker and a plain file all work without a log framework.

use std::io::Write;
use std::sync::Mutex;

use crate::util::format_utc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
}

impl Level {
    pub fn parse(text: &str) -> Option<Level> {
        match text.trim().to_ascii_lowercase().as_str() {
            "error" | "err" => Some(Level::Error),
            "warn" | "warning" => Some(Level::Warn),
            "info" => Some(Level::Info),
            "debug" | "trace" => Some(Level::Debug),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        }
    }
}

pub struct Logger {
    level: Level,
    write_lock: Mutex<()>,
}

impl Logger {
    pub fn new(level: Level) -> Logger {
        Logger {
            level,
            write_lock: Mutex::new(()),
        }
    }

    pub fn level(&self) -> Level {
        self.level
    }

    pub fn enabled(&self, level: Level) -> bool {
        level <= self.level
    }

    pub fn log(&self, level: Level, message: &str) {
        if !self.enabled(level) {
            return;
        }
        let line = format!(
            "{} {} {}",
            format_utc(crate::util::now_ts()),
            level.as_str(),
            message
        );
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = std::io::stdout().lock();
        // A closed stdout (for example under a killed service manager) must
        // never take the licence server down.
        let _ = writeln!(out, "{}", line);
        let _ = out.flush();
    }

    pub fn error(&self, message: &str) {
        self.log(Level::Error, message);
    }

    pub fn warn(&self, message: &str) {
        self.log(Level::Warn, message);
    }

    pub fn info(&self, message: &str) {
        self.log(Level::Info, message);
    }

    pub fn debug(&self, message: &str) {
        self.log(Level::Debug, message);
    }
}

/// Fields that make up the one access-log line per request. Handlers fill in
/// the identifiers they resolved; the HTTP layer adds method/path/status/ms.
#[derive(Clone, Debug, Default)]
pub struct LogFields {
    pub email_hash: String,
    pub license_uuid: String,
    pub reason: String,
}

impl LogFields {
    pub fn new() -> LogFields {
        LogFields::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_parse_and_order() {
        assert_eq!(Level::parse("debug"), Some(Level::Debug));
        assert_eq!(Level::parse(" WARN "), Some(Level::Warn));
        assert_eq!(Level::parse("nonsense"), None);
        assert!(Level::Error < Level::Warn);
        assert!(Level::Info < Level::Debug);
        let logger = Logger::new(Level::Info);
        assert!(logger.enabled(Level::Error));
        assert!(logger.enabled(Level::Info));
        assert!(!logger.enabled(Level::Debug));
    }
}
