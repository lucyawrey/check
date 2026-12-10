use check_core::diag::Sources;
use check_core::diag::{Code, Severity, Span};
use check_core::interp::{Panic, panic_code};
use check_core::lower::lower;
use check_core::{Checked, Files, Outcome, Report, check_program, panic_text, stop_text};
use wasmtime::{Caller, Engine, Linker, Store, Trap};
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

fn read_string(caller: &mut Caller<'_, WasiP1Ctx>, at: u32) -> Option<String> {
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

fn read_calls(caller: &mut Caller<'_, WasiP1Ctx>, at: u32, count: u32) -> Vec<usize> {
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

pub fn execute(
    wasm: &[u8],
    seed: u64,
    stdin: impl StdinStream + 'static,
    stdout: impl StdoutStream + 'static,
) -> wasmtime::Result<Executed> {
    let engine = Engine::default();
    let module = wasmtime::Module::new(&engine, wasm)?;
    let mut linker: Linker<WasiP1Ctx> = Linker::new(&engine);
    p1::add_to_linker_sync(&mut linker, |ctx| ctx)?;
    linker.func_wrap(
        "check",
        "panic",
        |mut caller: Caller<'_, WasiP1Ctx>,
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
    let ctx = WasiCtxBuilder::new().stdin(stdin).stdout(stdout).build_p1();
    let mut store = Store::new(&engine, ctx);
    let instance = linker.instantiate(&mut store, &module)?;
    let seed_random = instance.get_typed_func::<i64, ()>(&mut store, "check_seed_random")?;
    seed_random.call(&mut store, seed as i64)?;
    let start = instance.get_typed_func::<(), ()>(&mut store, "_start")?;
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
        Some(Err(e)) => {
            let code = Code::internal_error;
            let reason = Some(format!("{e:#}"));
            (
                Outcome::Panicked(code),
                Some(text(code, None, reason, Vec::new(), &sources)),
            )
        }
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
        None => {
            let reason = reason.map(|r| format!(": {r}")).unwrap_or_default();
            format!("panic[{code}]: {}{reason}\n", code.message())
        }
    }
}
