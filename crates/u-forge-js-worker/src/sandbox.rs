use std::io::{stdin, stdout};

use anyhow::{Result, ensure};
use rquickjs::{Context, Function, Promise, Runtime};
use seccompiler::{BpfProgram, SeccompAction, SeccompFilter};
use serde_json::{Value, json};

use super::wire;

fn isolate() -> Result<Context> {
    // Nothing from the controller has been read yet. Also close stderr:
    // native diagnostics and panic payloads must not reach host logs.
    // SAFETY: single-threaded helper; only descriptors 0 and 1 survive.
    unsafe {
        ensure!(libc::syscall(libc::SYS_close_range, 2u32, u32::MAX, 0) == 0);
        ensure!(libc::prctl(libc::PR_SET_DUMPABLE, 0) == 0);
        // Rust's stack overflow handler otherwise tries a forbidden sigaction.
        for signal in [libc::SIGSEGV, libc::SIGBUS] {
            ensure!(libc::signal(signal, libc::SIG_DFL) != libc::SIG_ERR);
        }
        for (resource, limit) in [
            (libc::RLIMIT_AS, 96 << 20),
            (libc::RLIMIT_STACK, 2 << 20),
            (libc::RLIMIT_CPU, 2),
            (libc::RLIMIT_CORE, 0),
            (libc::RLIMIT_FSIZE, 0),
        ] {
            let bounds = libc::rlimit {
                rlim_cur: limit,
                rlim_max: limit,
            };
            ensure!(libc::setrlimit(resource, &bounds) == 0);
        }
    }
    // QuickJS seeds its runtime and context from /dev/urandom. Do that
    // during trusted setup, before reading even the first length prefix.
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(u_forge_js_worker::HEAP_BYTES);
    runtime.set_max_stack_size(512 << 10);
    let context = Context::full(&runtime)?;
    // Workspace builds enable serde_json/preserve_order. Its IndexMap uses
    // RandomState, which seeds from OS entropy on first use per thread.
    // Seed this single worker thread before seccomp denies entropy access.
    let _ = std::hash::RandomState::new();
    // SAFETY: retire any descriptors opened during initialization.
    unsafe {
        ensure!(libc::syscall(libc::SYS_close_range, 2u32, u32::MAX, 0) == 0);
        let bounds = libc::rlimit {
            rlim_cur: 2,
            rlim_max: 2,
        };
        ensure!(libc::setrlimit(libc::RLIMIT_NOFILE, &bounds) == 0);
    }
    let syscalls = [
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_exit,
        libc::SYS_exit_group,
        libc::SYS_brk,
        libc::SYS_mmap,
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_madvise,
        libc::SYS_clock_gettime,
        libc::SYS_rt_sigreturn,
    ];
    let filter: BpfProgram = SeccompFilter::new(
        syscalls.into_iter().map(|nr| (nr, vec![])).collect(),
        SeccompAction::Errno(libc::EPERM as u32),
        SeccompAction::Allow,
        seccompiler::TargetArch::x86_64,
    )?
    .try_into()?;
    seccompiler::apply_filter(&filter)?;
    // Fail closed before ready even if an outer sandbox simulated success.
    // SAFETY: no pointer arguments to getpid.
    ensure!(
        unsafe { libc::syscall(libc::SYS_getpid) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    );
    Ok(context)
}

fn send(value: Value) -> Result<()> {
    wire::write(stdout(), &value.to_string())?;
    Ok(())
}

fn call(name: String, encoded: String, id: u32) -> Result<String> {
    ensure!(encoded.len() <= wire::FRAME && name.len() <= 128);
    let args: Value = serde_json::from_str(&encoded)?;
    send(json!({"type":"call_tool", "id":id, "name":name, "args":args}))?;
    Ok(wire::read(stdin())?)
}

fn evaluate(
    context: &Context,
    code: &str,
    tools: Vec<String>,
    bindings: String,
) -> rquickjs::Result<String> {
    context.with(|ctx| {
        let run: Function = ctx.eval(include_str!("worker.js"))?;
        let program: Function = ctx.eval(include_str!("program.js"))?;
        let invoke = Function::new(ctx.clone(), |name, args, id| {
            call(name, args, id).unwrap_or_else(|_| std::process::exit(1))
        })?;
        let log = Function::new(ctx.clone(), |text: String| {
            if text.len() > wire::FRAME || send(json!({"type":"log", "text":text})).is_err() {
                std::process::exit(1);
            }
        })?;
        let help: Function = ctx.eval(include_str!("help.js"))?;
        let fits_source = Function::new(ctx.clone(), |body: String| {
            body.len() <= u_forge_js_worker::MAX_CODE_BYTES
        })?;
        let result: Promise = run.call((
            code,
            invoke,
            log,
            tools,
            vec![help, program],
            bindings,
            fits_source,
        ))?;
        result.finish()
    })
}

pub fn run() -> Result<()> {
    let context = isolate()?;
    send(json!({"type":"ready"}))?;
    let exec: Value = serde_json::from_str(&wire::read(stdin())?)?;
    ensure!(exec["type"] == "exec");
    let code = exec["code"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing source"))?;
    let tools = serde_json::from_value(exec["tools"].clone())?;
    let outcome = match evaluate(&context, code, tools, exec["bindings"].to_string()) {
        Ok(text) => {
            let frame = json!({"type":"done","ok":true,"value":text,"error":null}).to_string();
            if frame.len() <= wire::FRAME {
                return Ok(wire::write(stdout(), &frame)?);
            }
            json!({"type":"done","ok":false,"value":null,"error":u_forge_js_worker::OUTPUT_LIMIT_ERROR})
        }
        Err(_) => {
            json!({"type":"done","ok":false,"value":null,"error":"JavaScript execution failed"})
        }
    };
    send(outcome)
}
