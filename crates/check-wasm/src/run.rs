use std::sync::Arc;

use check_core::diag::Sources;
use check_core::diag::{Code, Severity, Span};
use check_core::interp::{Panic, panic_code};
use check_core::lower::{lower, lower_tests};
use check_core::{
    Checked, Files, Outcome, Report, TEST_SEED, TestReport, TestResult, check_program, panic_line,
    panic_text, run_from, stop_text, test_stop_text, tests_in,
};
use wasmtime::{Caller, Engine, Instance, Linker, Store, Trap};
use wasmtime_wasi::WasiCtxBuilder;
use wasmtime_wasi::cli::{StdinStream, StdoutStream};
use wasmtime_wasi::p1::{self, WasiP1Ctx};

use crate::{RUNTIME, compile};

pub use wasmtime_wasi::p2::pipe::{MemoryInputPipe, MemoryOutputPipe};

pub enum Ended {
    Finished,
    Panicked(Code, Option<usize>, Option<String>, Vec<usize>),
    Stopped(usize, Option<String>),
}

pub struct Executed {
    pub ended: Ended,
    pub pages: u64,
}

#[derive(Debug)]
struct HostPanic(u32, u32, Option<String>, Vec<usize>);

impl std::fmt::Display for HostPanic {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "panic {} at {}", self.0, self.1)
    }
}

/// What a test's `run` calls: from a program's path and input, what it printed and the error
/// code it stopped with.
type Runner = dyn FnMut(&str, &str) -> (String, Option<String>) + Send;

/// A running program's state: WASI, and for a test what its `run` calls need.
struct State {
    wasi: WasiP1Ctx,
    runner: Option<Box<Runner>>,
    run_error: Option<String>,
}

fn read_string<T>(caller: &mut Caller<'_, T>, at: u32) -> Option<String> {
    if at == 0 {
        return None;
    }
    let memory = caller.get_export("memory")?.into_memory()?;
    let data = memory.data(&caller);
    let at = at as usize;
    let len = u32::from_le_bytes(data.get(at + 4..at + 8)?.try_into().ok()?) as usize;
    let bytes = data.get(at + 8..at + 8 + len)?;
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// A new string in the program's memory, or null for `None`.
fn new_string(caller: &mut Caller<'_, State>, text: Option<&str>) -> wasmtime::Result<u32> {
    let Some(text) = text else {
        return Ok(0);
    };
    let export = |caller: &mut Caller<'_, State>, name| caller.get_export(name).expect(name);
    let new = export(caller, "check_new_string")
        .into_func()
        .expect("a function");
    let at = new
        .typed::<u32, u32>(&*caller)?
        .call(&mut *caller, text.len() as u32)?;
    let memory = export(caller, "memory").into_memory().expect("a memory");
    memory.write(&mut *caller, at as usize + 8, text.as_bytes())?;
    Ok(at)
}

fn read_calls<T>(caller: &mut Caller<'_, T>, at: u32, count: u32) -> Vec<usize> {
    let Some(memory) = caller.get_export("memory").and_then(|m| m.into_memory()) else {
        return Vec::new();
    };
    let data = memory.data(&caller);
    let words = (0..count as usize).map(|i| at as usize + 4 * i);
    let calls =
        words.filter_map(|w| Some(u32::from_le_bytes(data.get(w..w + 4)?.try_into().ok()?)));
    calls.map(|c| c as usize).rev().collect()
}

impl std::error::Error for HostPanic {}

fn linker(engine: &Engine) -> wasmtime::Result<Linker<State>> {
    let mut linker: Linker<State> = Linker::new(engine);
    p1::add_to_linker_sync(&mut linker, |state: &mut State| &mut state.wasi)?;
    linker.func_wrap(
        "check",
        "panic",
        |mut caller: Caller<'_, State>,
         code: u32,
         at: u32,
         reason: u32,
         calls: u32,
         count: u32|
         -> wasmtime::Result<()> {
            let reason = read_string(&mut caller, reason);
            let calls = read_calls(&mut caller, calls, count);
            Err(wasmtime::Error::new(HostPanic(code, at, reason, calls)))
        },
    )?;
    linker.func_wrap(
        "check",
        "run",
        |mut caller: Caller<'_, State>, program: u32, input: u32| -> wasmtime::Result<u32> {
            let program = read_string(&mut caller, program).unwrap_or_default();
            let input = read_string(&mut caller, input).unwrap_or_default();
            let runner = caller.data_mut().runner.as_mut();
            let (output, error) =
                runner.expect("the checker only allows `run` in tests")(&program, &input);
            caller.data_mut().run_error = error;
            new_string(&mut caller, Some(&output))
        },
    )?;
    linker.func_wrap(
        "check",
        "run_error",
        |mut caller: Caller<'_, State>| -> wasmtime::Result<u32> {
            let error = caller.data_mut().run_error.take();
            new_string(&mut caller, error.as_deref())
        },
    )?;
    Ok(linker)
}

/// Seeds a fresh instance of `module` and calls its export `name`.
fn call(
    linker: &Linker<State>,
    module: &wasmtime::Module,
    name: &str,
    seed: u64,
    stdin: impl StdinStream + 'static,
    stdout: impl StdoutStream + 'static,
    runner: Option<Box<Runner>>,
) -> wasmtime::Result<Executed> {
    let wasi = WasiCtxBuilder::new().stdin(stdin).stdout(stdout).build_p1();
    let state = State {
        wasi,
        runner,
        run_error: None,
    };
    let mut store = Store::new(module.engine(), state);
    let instance: Instance = linker.instantiate(&mut store, module)?;
    let seed_random = instance.get_typed_func::<i64, ()>(&mut store, "check_seed_random")?;
    seed_random.call(&mut store, seed as i64)?;
    let start = instance.get_typed_func::<(), ()>(&mut store, name)?;
    let ended = match start.call(&mut store, ()) {
        Ok(()) => Ended::Finished,
        Err(e) => match e.downcast_ref::<HostPanic>() {
            Some(HostPanic(check_runtime::STOP, at, reason, _)) => {
                Ended::Stopped(*at as usize, reason.clone())
            }
            Some(HostPanic(code, at, reason, calls)) => {
                let p = check_runtime::Panic::ALL[*code as usize];
                let (at, calls) = match (*at, calls.split_first()) {
                    (0, Some((call, rest))) => (*call, rest.to_vec()),
                    (at, _) => (at as usize, calls.clone()),
                };
                Ended::Panicked(panic_code(p), Some(at), reason.clone(), calls)
            }
            None if e.downcast_ref::<Trap>() == Some(&Trap::StackOverflow) => {
                Ended::Panicked(Code::stack_overflow, None, None, Vec::new())
            }
            None => return Err(e),
        },
    };
    let memory = instance
        .get_memory(&mut store, "memory")
        .expect("the runtime exports its memory");
    Ok(Executed {
        ended,
        pages: memory.size(&store),
    })
}

pub fn execute(
    wasm: &[u8],
    seed: u64,
    stdin: impl StdinStream + 'static,
    stdout: impl StdoutStream + 'static,
) -> wasmtime::Result<Executed> {
    let engine = Engine::default();
    let module = wasmtime::Module::new(&engine, wasm)?;
    call(
        &linker(&engine)?,
        &module,
        "_start",
        seed,
        stdin,
        stdout,
        None,
    )
}

/// Runs the tests in `entry` and the user's own units it imports, each in a fresh instance.
pub fn run_tests(entry: &str, files: Arc<dyn Files + Send + Sync>) -> TestReport {
    let Checked {
        program,
        library,
        info,
        diagnostics,
        sources,
    } = check_program(entry, &*files, true);
    let mut report = TestReport {
        tests: Vec::new(),
        diagnostics,
        sources,
    };
    if (report.diagnostics.iter()).any(|d| d.severity == Severity::Error) {
        return report;
    }
    let tests = tests_in(&program, &report.sources);
    let keys: Vec<String> = tests.iter().map(|t| t.key.clone()).collect();
    let compiled = lower_tests(&program, &library, &info, &keys)
        .and_then(|p| compile(&p, RUNTIME))
        .map_err(|d| d.render(&report.sources, false));
    let engine = Engine::default();
    let module = compiled.and_then(|wasm| {
        let module = wasmtime::Module::new(&engine, wasm).and_then(|m| Ok((m, linker(&engine)?)));
        module.map_err(|e| internal(e, &report.sources))
    });
    for (i, test) in tests.into_iter().enumerate() {
        let output = MemoryOutputPipe::new(usize::MAX);
        let failure = match &module {
            Err(failure) => Some(failure.clone()),
            Ok((module, linker)) => {
                let files = files.clone();
                let from = test.path.clone();
                let runner = move |path: &str, input: &str| {
                    run_from(&from, path, &*files, |entry| {
                        let output = MemoryOutputPipe::new(usize::MAX);
                        let input = MemoryInputPipe::new(input.to_string());
                        let seed = Some(TEST_SEED);
                        let report = run_program(entry, &*files, true, seed, input, output.clone());
                        (
                            report,
                            String::from_utf8_lossy(&output.contents()).into_owned(),
                        )
                    })
                };
                let stdin = MemoryInputPipe::new("");
                let name = format!("check_test_{i}");
                let ran = call(
                    linker,
                    module,
                    &name,
                    TEST_SEED,
                    stdin,
                    output.clone(),
                    Some(Box::new(runner)),
                );
                match ran.map(|e| e.ended) {
                    Ok(Ended::Finished) => None,
                    Ok(Ended::Panicked(code, at, reason, calls)) => {
                        Some(text(code, at, reason, calls, &report.sources))
                    }
                    Ok(Ended::Stopped(at, err)) => {
                        Some(test_stop_text(Span::new(at, at), err, &report.sources))
                    }
                    Err(e) => Some(internal(e, &report.sources)),
                }
            }
        };
        report.tests.push(TestResult {
            name: test.name,
            output: String::from_utf8_lossy(&output.contents()).into_owned(),
            failure,
        });
    }
    report
}

fn internal(e: wasmtime::Error, sources: &Sources) -> String {
    let reason = Some(format!("{e:#}"));
    text(Code::internal_error, None, reason, Vec::new(), sources)
}

pub fn run_program(
    entry: &str,
    files: &dyn Files,
    allow_private: bool,
    seed: Option<u64>,
    stdin: impl StdinStream + 'static,
    stdout: impl StdoutStream + 'static,
) -> Report {
    let Checked {
        program,
        library,
        info,
        mut diagnostics,
        sources,
    } = check_program(entry, files, allow_private);
    let compiled = if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        None
    } else {
        match lower(&program, &library, &info).and_then(|p| compile(&p, RUNTIME)) {
            Ok(wasm) => Some(wasm),
            Err(d) => {
                diagnostics.push(d);
                None
            }
        }
    };
    let (outcome, panic_text) = match compiled.map(|wasm| {
        execute(
            &wasm,
            seed.unwrap_or_else(check_core::fresh_seed),
            stdin,
            stdout,
        )
    }) {
        None => (Outcome::CheckFailed, None),
        Some(Ok(Executed { ended, .. })) => match ended {
            Ended::Finished => (Outcome::Finished, None),
            Ended::Panicked(code, at, reason, calls) => (
                Outcome::Panicked(code),
                Some(text(code, at, reason, calls, &sources)),
            ),
            Ended::Stopped(at, err) => (
                Outcome::Stopped,
                Some(stop_text(Span::new(at, at), err, &sources)),
            ),
        },
        Some(Err(e)) => (
            Outcome::Panicked(Code::internal_error),
            Some(internal(e, &sources)),
        ),
    };
    Report {
        outcome,
        diagnostics,
        panic_text,
        sources,
    }
}

fn text(
    code: Code,
    at: Option<usize>,
    reason: Option<String>,
    calls: Vec<usize>,
    sources: &Sources,
) -> String {
    match at {
        Some(at) => {
            let span = Span::new(at, at);
            let p = Panic {
                code,
                span,
                reason,
                stack: calls.into_iter().map(|c| Span::new(c, c)).collect(),
            };
            panic_text(&p, sources)
        }
        None => panic_line(code, reason.as_deref()),
    }
}
