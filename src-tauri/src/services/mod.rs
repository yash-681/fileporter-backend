//! Long-running jobs, written against `Store` + `EventSink` so they run the
//! same in the app and in tests.

#[cfg(test)]
mod dupfix_bench;
pub mod junk_watch;
pub mod scan;
#[cfg(test)]
mod scan_bench;
pub mod watch;
