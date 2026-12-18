mod compile;
mod module;
#[cfg(feature = "run")]
mod run;

pub use compile::compile;
pub use module::{Module, RUNTIME};
#[cfg(feature = "run")]
pub use run::{
    Ended, Executed, MemoryInputPipe, MemoryOutputPipe, execute, run_program, run_tests,
};
