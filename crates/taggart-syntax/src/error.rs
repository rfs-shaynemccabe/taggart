use std::fmt;

use pest::error::{Error as PestError, InputLocation, LineColLocation};
use pest::RuleType;
use taggart_model::Span;

/// A syntax error with its position in the source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxError {
    pub message: String,
    pub span: Span,
}

impl SyntaxError {
    pub(crate) fn at(message: impl Into<String>, span: Span) -> SyntaxError {
        SyntaxError { message: message.into(), span }
    }

    pub(crate) fn from_pest<R: RuleType>(err: PestError<R>) -> SyntaxError {
        let (start, end) = match err.location {
            InputLocation::Pos(p) => (p, p),
            InputLocation::Span((s, e)) => (s, e),
        };
        let (line, col) = match err.line_col {
            LineColLocation::Pos(p) => p,
            LineColLocation::Span(p, _) => p,
        };
        let err = err.renamed_rules(|rule| format!("{rule:?}").replace('_', "-"));
        SyntaxError {
            message: err.variant.message().into_owned(),
            span: Span { start: start as u32, end: end as u32, line: line as u32, col: col as u32 },
        }
    }

    /// A rich report over the given source.
    #[cfg(feature = "diagnostics")]
    pub fn report(&self, name: &str, source: &str) -> Report {
        let len = (self.span.end.saturating_sub(self.span.start)).max(1) as usize;
        Report {
            message: self.message.clone(),
            code: miette::NamedSource::new(name, source.to_string()),
            span: (self.span.start as usize, len).into(),
        }
    }
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.span.line, self.span.col, self.message)
    }
}

impl std::error::Error for SyntaxError {}

/// A `miette` diagnostic for a syntax error.
#[cfg(feature = "diagnostics")]
#[derive(Debug, thiserror::Error, miette::Diagnostic)]
#[error("{message}")]
#[diagnostic(code(taggart::syntax))]
pub struct Report {
    message: String,
    #[source_code]
    code: miette::NamedSource<String>,
    #[label("here")]
    span: miette::SourceSpan,
}
