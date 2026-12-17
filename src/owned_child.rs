use std::{os::unix::process::CommandExt as _, process::Command};

/// Give each child a group its owner can stop and request SIGTERM on parent death.
pub(super) fn configure(command: &mut Command) {
    command.process_group(0);
    // SAFETY: the pre-exec hook only sets the signal and reports errno.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}
