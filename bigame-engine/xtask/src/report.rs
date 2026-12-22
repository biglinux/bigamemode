//! One line per check, and whether any failed.

use std::fmt::Display;
use std::process::ExitCode;

#[derive(Default)]
pub struct Report {
    failures: usize,
}

impl Report {
    pub fn check(&mut self, passed: bool, success: impl Display, failure: impl Display) {
        if passed {
            println!("  ok    {success}");
        } else {
            println!("  FAIL  {failure}");
            self.failures += 1;
        }
    }

    pub fn failed(&self) -> bool {
        self.failures > 0
    }

    /// Prints the verdict and turns it into the exit status.
    pub fn finish(&self, success: &str) -> ExitCode {
        if self.failed() {
            println!("\n{} check(s) failed", self.failures);
            ExitCode::FAILURE
        } else {
            println!("\n{success}");
            ExitCode::SUCCESS
        }
    }
}
