//! Output of an in-process cron job: printed as it happens and captured per thread so the job
//! runner can record it.
use std::cell::RefCell;

thread_local! {
    static NATIVE_JOB_OUTPUT: RefCell<String> = const { RefCell::new(String::new()) };
}

pub fn reset_native_job_output() {
    NATIVE_JOB_OUTPUT.with(|output| output.borrow_mut().clear());
}

pub fn take_native_job_output() -> String {
    NATIVE_JOB_OUTPUT.with(|output| std::mem::take(&mut *output.borrow_mut()))
}

pub fn native_job_line(line: &str, error: bool) {
    if error {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
    NATIVE_JOB_OUTPUT.with(|output| {
        let mut output = output.borrow_mut();
        output.push_str(line);
        output.push('\n');
    });
}
