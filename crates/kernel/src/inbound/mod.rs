//! Provider events received at `POST /_in/{endpoint}` (`docs/design/inbound-events.md`).
//!
//! An [`endpoint`] names its owning plugin, a verification [`scheme`] and how
//! an event finds its tenant ([`route`]); [`intake`] verifies a request, then
//! stores the event once and queues its job in one transaction.

pub mod endpoint;
pub mod intake;
pub mod route;
pub mod scheme;
