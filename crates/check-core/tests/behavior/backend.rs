pub use check_core::{run_program, run_source};

use check_core::TestReport;
use check_core::modules::MemFiles;

pub fn run_tests(entry: &str, files: MemFiles) -> TestReport {
    check_core::run_tests(entry, &files)
}
