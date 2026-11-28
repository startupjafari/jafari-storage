//! Ports: the interfaces the core requires from the outside world.
//!
//! They live here (not in the adapter crates) so that adapters depend on the
//! core and never the other way round — the crate graph stays acyclic.

mod admin_users;
mod blob;
mod metadata;
mod placement;
mod rbac;
mod restore;
mod search;
mod sts;

pub use admin_users::*;
pub use blob::*;
pub use metadata::*;
pub use placement::*;
pub use rbac::*;
pub use restore::*;
pub use search::*;
pub use sts::*;
