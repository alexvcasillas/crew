//! JSON-RPC style messages, one JSON object per line, with no `Content-Length` headers and no `"jsonrpc"` field.

pub mod client;
pub mod events;
pub mod proto;

pub use client::{CodexConn, CodexError, Incoming, RequestId};
pub use events::CodexTranslator;
