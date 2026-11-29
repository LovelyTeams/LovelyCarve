//! filesystem / docker domain modules.

pub(in crate::core) mod bolt;
pub(in crate::core) mod containerd;
pub(in crate::core) mod ext4_directory;
pub mod host_docker;
pub(in crate::core) mod host_docker_overlay;

pub(in crate::core) mod mapping_cache;
