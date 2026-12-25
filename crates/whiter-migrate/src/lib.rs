//! Import of virtual machines from other hypervisors, the library of installation media and disk
//! images, and the catalog of verified downloads that fills it.

#![forbid(unsafe_code)]

mod catalog;
mod esxi;
mod library;
mod machine;
mod manifest;
mod ovf;
mod proxmox;
mod vma;
mod vmx;

pub use catalog::{Catalog, CatalogEntry, Mirror};
pub use esxi::EsxiSource;
pub use library::{Library, LibraryDirs, LibraryFile, LibraryKind, StoredFile};
pub use machine::{ForeignDisk, ForeignMachine, ForeignNic, extract_disks, inspect, verify};
pub use whiter_core::Progress;
