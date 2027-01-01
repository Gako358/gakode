mod diff;
mod prose;
mod render;
mod service;
mod syntax;

pub use diff::{DiffHighlight, UnifiedRow, unified_rows};
pub use prose::{Mark, ProseRole, prose_marks};
pub use render::{code_spans, diff_line, extend_tint, unified_line};
#[cfg(any(test, feature = "testing"))]
pub use service::settle;
#[cfg(feature = "testing")]
pub use service::test_support;
pub use service::{Code, CodeLine, code};
