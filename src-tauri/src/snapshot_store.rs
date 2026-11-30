//! Authoritative per-context snapshot store for the refresh pipeline
//! (`docs/refresh-pipeline.md` §2, §3, §5): rows with owner mapping,
//! per-instance generation, monotonic revision and the legacy/progressive
//! projections. Implemented by the store owner (T04).
