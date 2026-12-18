use std::{
    fs, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
    path::{Path, PathBuf},
    ptr,
};

use anyhow::{Context as _, Result};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};

pub(crate) struct ProcessJob {
    job: OwnedHandle,
    gate: PathBuf,
    _directory: tempfile::TempDir,
}

impl ProcessJob {
    pub fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let gate = directory.path().join("start");
        let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error()).context("создание группы процессов");
        }
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                ptr::from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error()).context("настройка группы процессов");
        }
        Ok(Self {
            job,
            gate,
            _directory: directory,
        })
    }

    pub fn gate(&self) -> &Path {
        &self.gate
    }

    pub fn start(&self, process: RawHandle) -> Result<()> {
        if unsafe { AssignProcessToJobObject(self.job.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error()).context("подключение процесса к группе");
        }
        fs::File::create(&self.gate).context("разрешение запуска процесса")?;
        Ok(())
    }
}
