#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetErrorMode,
        };
        use windows_sys::Win32::System::ErrorReporting::{WER_FAULT_REPORTING_NO_UI, WerSetFlags};
        // Apply only to this process. Collection never changes a target's error mode.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX);
            WerSetFlags(WER_FAULT_REPORTING_NO_UI);
        }
        std::panic::set_hook(Box::new(|Info| {
            tasklens_monitor::ui::Log(&format!("[TaskLens:Application] {Info}"));
        }));
        let Result = tasklens_monitor::setup::Route().and_then(|Handled| {
            if Handled {
                Ok(())
            } else {
                tasklens_monitor::ui::Run()
            }
        });
        if let Err(Error) = Result {
            tasklens_monitor::ui::Log(&format!("[TaskLens:Application] {Error}"));
            std::process::exit(1);
        }
    }
    #[cfg(not(windows))]
    eprintln!("[TaskLens:Application] The native application requires Windows.");
}
