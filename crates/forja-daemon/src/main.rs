mod instance;
mod ipc;
mod logging;

use std::env;
use std::io;
use std::process::ExitCode;

use forja_core::{AppPaths, DaemonStatus, Store, VERSION, sanitize_log_message};
use forja_protocol::{AuthToken, IpcServer};
use instance::AcquireResult;
use logging::Logger;

fn main() -> ExitCode {
    match run_cli() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("forjad: {}", sanitize_log_message(&error.to_string()));
            ExitCode::from(1)
        }
    }
}

fn run_cli() -> io::Result<ExitCode> {
    let mut arguments = env::args().skip(1);
    let Some(command) = arguments.next() else {
        print_help();
        return Ok(ExitCode::from(2));
    };
    if arguments.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected exactly one command; run 'forjad --help'",
        ));
    }

    match command.as_str() {
        "--help" | "-h" | "help" => {
            print_help();
            Ok(ExitCode::SUCCESS)
        }
        "--version" | "-V" => {
            println!("forjad {VERSION}");
            Ok(ExitCode::SUCCESS)
        }
        "run" => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(run_daemon())
        }
        "stop" => {
            let paths = AppPaths::discover()?;
            if instance::request_shutdown(&paths)? {
                println!("shutdown requested");
            } else {
                println!("daemon is not running");
            }
            Ok(ExitCode::SUCCESS)
        }
        "status" => {
            let paths = AppPaths::discover()?;
            if instance::is_running(&paths)? {
                println!("running");
                Ok(ExitCode::SUCCESS)
            } else {
                println!("stopped");
                Ok(ExitCode::from(3))
            }
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown command '{command}'; run 'forjad --help'"),
        )),
    }
}

async fn run_daemon() -> io::Result<ExitCode> {
    let paths = AppPaths::discover()?;
    let guard = match instance::InstanceGuard::acquire(&paths)? {
        AcquireResult::Acquired(guard) => guard,
        AcquireResult::AlreadyRunning => {
            println!("daemon is already running");
            return Ok(ExitCode::SUCCESS);
        }
    };

    paths.ensure_root()?;
    let logger = Logger::open(&paths.log_path())?;
    let token = AuthToken::load_or_create(&paths)?;
    let ipc_server = IpcServer::bind(&paths)?;
    let store = Store::open(&paths)?;
    store.handle().record_status(DaemonStatus::Running).await?;
    logger.info(&format!(
        "daemon started; version={VERSION}; pid={}",
        std::process::id()
    ));

    let raw_handle = guard.wait_handle();
    let mut shutdown_wait =
        tokio::task::spawn_blocking(move || instance::wait_for_shutdown(raw_handle));

    let ipc = ipc::serve(ipc_server, token, paths.clone(), store.handle());
    tokio::pin!(ipc);
    let ipc_error = tokio::select! {
        result = &mut shutdown_wait => {
            join_result(result)??;
            None
        }
        result = tokio::signal::ctrl_c() => {
            result?;
            guard.signal_shutdown()?;
            join_result(shutdown_wait.await)??;
            None
        }
        result = &mut ipc => {
            Some(match result {
                Ok(()) => io::Error::other("IPC server stopped unexpectedly"),
                Err(error) => error,
            })
        }
    };

    store.handle().record_status(DaemonStatus::Stopped).await?;
    store.shutdown().await?;
    logger.info("daemon stopped cleanly");
    if let Some(error) = ipc_error {
        Err(error)
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

fn join_result(
    result: Result<io::Result<()>, tokio::task::JoinError>,
) -> io::Result<io::Result<()>> {
    result.map_err(|error| io::Error::other(format!("shutdown waiter failed: {error}")))
}

fn print_help() {
    println!(
        "Forja daemon {VERSION}\n\n\
         Usage: forjad <COMMAND>\n\n\
         Commands:\n  \
           run       Run the daemon in the foreground\n  \
           stop      Request a controlled daemon shutdown\n  \
           status    Report whether this user's daemon is running\n  \
           --version Print the daemon version"
    );
}
