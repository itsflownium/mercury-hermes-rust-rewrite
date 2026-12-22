//! The normal process-wrap job resumes the suspended leader after post_spawn.
use super::*;
use process_wrap::tokio::CommandWrapper;
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use windows_sys::Win32::System::JobObjects::*;
#[derive(Debug)]
pub(super) struct Limit(pub SandboxPolicy);
impl CommandWrapper for Limit {
    fn post_spawn(
        &mut self,
        _: &mut Command,
        child: &mut tokio::process::Child,
        _: &CommandWrap,
    ) -> io::Result<()> {
        let process = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("Missing child handle"))?;
        // SAFETY: Both optional arguments are null for an unnamed, non-inheritable job.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: This newly returned handle is transferred to exactly one owner.
        let job = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let basic = &mut info.BasicLimitInformation;
        if let Some(count) = self.0.processes {
            basic.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            basic.ActiveProcessLimit = count;
        }
        if let Some(cpu) = self.0.cpu_seconds {
            basic.LimitFlags |= JOB_OBJECT_LIMIT_JOB_TIME;
            basic.PerJobUserTimeLimit = i64::from(cpu) * 10_000_000;
        }
        if let Some(bytes) = self.0.memory_bytes {
            basic.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
            info.JobMemoryLimit =
                usize::try_from(bytes).map_err(|_| io::Error::other("Invalid job memory limit"))?;
        }
        // SAFETY: Both information buffers have the specified Windows layout.
        // The suspended child and job handles remain live for these calls.
        unsafe {
            if SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                size_of_val(&info) as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            if self.0.restrict_ui {
                let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                    UIRestrictionsClass: JOB_OBJECT_UILIMIT_READCLIPBOARD
                        | JOB_OBJECT_UILIMIT_WRITECLIPBOARD
                        | JOB_OBJECT_UILIMIT_DESKTOP
                        | JOB_OBJECT_UILIMIT_HANDLES,
                };
                if SetInformationJobObject(
                    handle,
                    JobObjectBasicUIRestrictions,
                    std::ptr::from_ref(&ui).cast(),
                    size_of_val(&ui) as u32,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            // Closing this additional handle leaves limits in force while members
            // live. The outer process-wrap job owns cancellation and tree cleanup.
            if AssignProcessToJobObject(job.as_raw_handle(), process) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}
