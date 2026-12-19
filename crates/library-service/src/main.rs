mod api;
mod books;
mod config;

use anyhow::Result;
use std::path::PathBuf;

fn config_path() -> Result<PathBuf> {
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config" {
            return args.next().map(PathBuf::from).ok_or_else(|| anyhow::anyhow!("Missing config path"));
        }
    }
    Ok(std::env::current_dir()?.join("config.json"))
}

fn main() -> Result<()> {
    #[cfg(windows)]
    if std::env::args_os().any(|a| a == "--service") {
        return windows::dispatch();
    }
    let path = config_path()?;
    tokio::runtime::Runtime::new()?.block_on(api::serve(path, async {
        let _ = tokio::signal::ctrl_c().await;
    }))
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{ffi::OsString, time::Duration};
    use windows_service::{
        define_windows_service, service::{ServiceControl, ServiceControlAccept, ServiceExitCode,
        ServiceState, ServiceStatus, ServiceType}, service_control_handler::{self, ServiceControlHandlerResult},
        service_dispatcher,
    };
    const NAME: &str = "PersonalBookLibrary";
    define_windows_service!(ffi_main, service_main);

    pub fn dispatch() -> Result<()> {
        service_dispatcher::start(NAME, ffi_main)?;
        Ok(())
    }

    fn service_main(_: Vec<OsString>) {
        if let Err(error) = run() { eprintln!("{error:#}"); }
    }

    fn run() -> Result<()> {
        let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
        let handle = service_control_handler::register(NAME, move |event| match event {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = stop_tx.send(true);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        })?;
        let status = |state, accept, code| ServiceStatus {
            service_type: ServiceType::OWN_PROCESS, current_state: state,
            controls_accepted: accept, exit_code: ServiceExitCode::Win32(code),
            checkpoint: 0, wait_hint: Duration::default(), process_id: None,
        };
        let result = (|| -> Result<()> {
            let path = config_path()?;
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async {
                let prepare = api::prepare(path);
                tokio::pin!(prepare);
                let mut ticker = tokio::time::interval(Duration::from_secs(5));
                let mut checkpoint = 0;
                let server = loop {
                    tokio::select! {
                        result = &mut prepare => break result?,
                        _ = ticker.tick() => {
                            checkpoint += 1;
                            let mut pending = status(ServiceState::StartPending, ServiceControlAccept::empty(), 0);
                            pending.checkpoint = checkpoint;
                            pending.wait_hint = Duration::from_secs(120);
                            handle.set_service_status(pending)?;
                        }
                    }
                };
                handle.set_service_status(status(ServiceState::Running,
                    ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN, 0))?;
                server.run(async move { let _ = stop_rx.wait_for(|v| *v).await; }).await
            })
        })();
        handle.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty(),
            if result.is_ok() { 0 } else { 1 }))?;
        result
    }
}
