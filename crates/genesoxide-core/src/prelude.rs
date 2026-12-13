//! The `alloc` names that `std`'s prelude brings into scope, imported
//! explicitly so modules build the same with and without the `std` feature.

pub use alloc::boxed::Box;
pub use alloc::format;
pub use alloc::string::{String, ToString};
pub use alloc::vec;
pub use alloc::vec::Vec;
