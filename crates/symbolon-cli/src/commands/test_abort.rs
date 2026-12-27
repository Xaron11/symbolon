//! Debug builds only: `SYMBOLON_TEST_ABORT_AT` names a step of applying a plan, such as
//! `publishing`, at which the process dies as if it was killed. Release builds never read it.

use symbolon_core::exec::ExecOptions;

pub(super) fn apply(options: ExecOptions) -> ExecOptions {
    match std::env::var("SYMBOLON_TEST_ABORT_AT") {
        Ok(step) => options.checkpoint(move |_, at| {
            if format!("{at:?}").eq_ignore_ascii_case(&step) {
                std::process::abort();
            }
            Ok(())
        }),
        Err(_) => options,
    }
}
