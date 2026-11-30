//! Per-instance Provider execution for the concurrent refresh pipeline
//! (`docs/refresh-pipeline.md` §10): the existing retry, non-retryable error
//! classification and stabilization, packaged as one `InstanceRunner` call.
//! Implemented by the runtime owner (T02).
