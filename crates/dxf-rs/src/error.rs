//! 解析错误：带 DXF 行号（1 基，值行行号）。

use std::fmt;

/// 带行号的解析错误。`line == 0` 表示与具体组码行无关（如 IO 错误）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DxfError {
    pub line: usize,
    pub message: String,
}

impl DxfError {
    pub fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }

    pub fn io(message: impl Into<String>) -> Self {
        Self::new(0, message)
    }
}

impl fmt::Display for DxfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "DXF error: {}", self.message)
        } else {
            write!(f, "DXF parse error at line {}: {}", self.line, self.message)
        }
    }
}

impl std::error::Error for DxfError {}

pub type Result<T> = std::result::Result<T, DxfError>;
