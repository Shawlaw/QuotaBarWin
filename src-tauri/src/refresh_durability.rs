//! Durability behind the refresh pipeline (`docs/refresh-pipeline.md` §6, §7):
//! the single ordered snapshot writer with atomic replace, the cross-process
//! owner-lease file lock and the transition event recorder. Implemented by the
//! durability owner (T05).
