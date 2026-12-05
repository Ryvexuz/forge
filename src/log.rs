//! Lightweight structured logger with level filtering and thread-safe sinks.

use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    pub level: Level,
    pub target: String,
    pub message: String,
    pub fields: Vec<(String, String)>,
}

pub trait LogSink: Send + Sync {
    fn emit(&self, record: &LogRecord);
}

#[derive(Default)]
pub struct MemorySink {
    records: Mutex<Vec<LogRecord>>,
}

impl MemorySink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn records(&self) -> Vec<LogRecord> {
        self.records.lock().expect("log sink poisoned").clone()
    }
}

impl LogSink for MemorySink {
    fn emit(&self, record: &LogRecord) {
        self.records.lock().expect("log sink poisoned").push(record.clone());
    }
}

pub struct Logger {
    max_level: Level,
    sink: Arc<dyn LogSink>,
}

impl Logger {
    pub fn new(max_level: Level, sink: Arc<dyn LogSink>) -> Self {
        Self { max_level, sink }
    }

    pub fn log(&self, level: Level, target: &str, message: &str, fields: &[(&str, &str)]) {
        if level > self.max_level {
            return;
        }
        let rec = LogRecord {
            level,
            target: target.to_string(),
            message: message.to_string(),
            fields: fields
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        self.sink.emit(&rec);
    }
}
