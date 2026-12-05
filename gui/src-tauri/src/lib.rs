use std::path::PathBuf;

use tauri::{Emitter, Manager};

use error::GuiError;
use runner::{
    JobGuard, JobRunner, MergeResult, ProgressPayload, ProgressSink, ShutdownDecision,
    ShutdownTarget, SplitResult, VerifyResult, execute_merge_with_guard, execute_split_with_guard,
    execute_verify_with_guard,
};

pub mod error;
pub mod runner;

struct ChannelProgressSink<F> {
    send: F,
}

impl<F> ChannelProgressSink<F> {
    fn new(send: F) -> Self {
        Self { send }
    }
}

impl<F, E> ProgressSink for ChannelProgressSink<F>
where
    F: FnMut(ProgressPayload) -> Result<(), E>,
{
    fn emit(&mut self, payload: ProgressPayload) {
        // Ignore IPC send errors (for example, a closed webview) so the core
        // operation and JobGuard cleanup still complete without panicking.
        let _ = (self.send)(payload);
    }
}

struct WorkerScope<F: FnOnce()> {
    guard: Option<JobGuard>,
    on_after_drop: Option<F>,
}

impl<F: FnOnce()> Drop for WorkerScope<F> {
    fn drop(&mut self) {
        // Release the job guard (and advance Pending -> Ready) before scheduling
        // shutdown delivery on the main thread.
        drop(self.guard.take());
        if let Some(schedule) = self.on_after_drop.take() {
            schedule();
        }
    }
}

fn deliver_pending_shutdown<D, E>(runner: &JobRunner, mut destroy_window: D, mut exit_app: E)
where
    D: FnMut(),
    E: FnMut(),
{
    match runner.take_pending_shutdown() {
        Some(ShutdownTarget::CloseWindow) => destroy_window(),
        Some(ShutdownTarget::ExitApp) => exit_app(),
        None => {}
    }
}

fn run_worker_with_completion<T, W, S, D, E>(
    guard: JobGuard,
    runner: JobRunner,
    work: W,
    schedule_main: S,
    mut destroy_window: D,
    mut exit_app: E,
) -> Result<T, GuiError>
where
    W: FnOnce(&JobGuard) -> Result<T, GuiError>,
    S: FnOnce(Box<dyn FnOnce() + Send>),
    D: FnMut() + Send + 'static,
    E: FnMut() + Send + 'static,
{
    let scope = WorkerScope {
        guard: Some(guard),
        on_after_drop: Some(move || {
            schedule_main(Box::new(move || {
                deliver_pending_shutdown(&runner, &mut destroy_window, &mut exit_app);
            }));
        }),
    };
    let guard_ref = scope
        .guard
        .as_ref()
        .expect("JobGuard must stay armed while worker runs");
    work(guard_ref)
}

fn apply_shutdown_event<P, E>(
    runner: &JobRunner,
    target: ShutdownTarget,
    prevent: P,
    emit_cancelling: E,
) -> ShutdownDecision
where
    P: FnOnce(),
    E: FnOnce(),
{
    let decision = runner.request_shutdown(target);
    if decision == ShutdownDecision::DeferAndCancel {
        prevent();
        emit_cancelling();
    }
    decision
}

async fn dispatch_job<T, W>(
    app: tauri::AppHandle,
    runner: &JobRunner,
    work: W,
) -> Result<T, GuiError>
where
    T: Send + 'static,
    W: FnOnce(&JobGuard) -> Result<T, GuiError> + Send + 'static,
{
    let guard = runner.begin_job()?;
    let runner_for_worker = runner.clone();
    let app_for_schedule = app.clone();
    let app_for_window = app.clone();
    let app_for_exit = app;

    let join_res = tauri::async_runtime::spawn_blocking(move || {
        run_worker_with_completion(
            guard,
            runner_for_worker,
            work,
            move |cb| {
                // If the event loop has already stopped, ignore scheduling failure
                // without panicking during cleanup.
                let _ = app_for_schedule.run_on_main_thread(cb);
            },
            move || {
                if let Some(window) = app_for_window.get_webview_window("main") {
                    let _ = window.destroy();
                }
            },
            move || {
                app_for_exit.exit(0);
            },
        )
    })
    .await;

    match join_res {
        Ok(res) => res,
        Err(_) => Err(GuiError::worker_failed()),
    }
}

#[tauri::command]
async fn run_split(
    app: tauri::AppHandle,
    state: tauri::State<'_, JobRunner>,
    input_path: PathBuf,
    output_dir: Option<PathBuf>,
    chunk_size_mib: u64,
    on_progress: tauri::ipc::Channel<ProgressPayload>,
) -> Result<SplitResult, GuiError> {
    dispatch_job(app, &state, move |guard| {
        let mut sink = ChannelProgressSink::new(move |payload| on_progress.send(payload));
        execute_split_with_guard(
            guard,
            &input_path,
            output_dir.as_deref(),
            chunk_size_mib,
            &mut sink,
        )
    })
    .await
}

#[tauri::command]
async fn run_verify(
    app: tauri::AppHandle,
    state: tauri::State<'_, JobRunner>,
    bundle_path: PathBuf,
    on_progress: tauri::ipc::Channel<ProgressPayload>,
) -> Result<VerifyResult, GuiError> {
    dispatch_job(app, &state, move |guard| {
        let mut sink = ChannelProgressSink::new(move |payload| on_progress.send(payload));
        execute_verify_with_guard(guard, &bundle_path, &mut sink)
    })
    .await
}

#[tauri::command]
async fn run_merge(
    app: tauri::AppHandle,
    state: tauri::State<'_, JobRunner>,
    bundle_path: PathBuf,
    output_path: Option<PathBuf>,
    force: bool,
    on_progress: tauri::ipc::Channel<ProgressPayload>,
) -> Result<MergeResult, GuiError> {
    dispatch_job(app, &state, move |guard| {
        let mut sink = ChannelProgressSink::new(move |payload| on_progress.send(payload));
        execute_merge_with_guard(
            guard,
            &bundle_path,
            output_path.as_deref(),
            force,
            &mut sink,
        )
    })
    .await
}

#[tauri::command]
fn cancel_operation(state: tauri::State<'_, JobRunner>) -> Result<(), GuiError> {
    state.cancel();
    Ok(())
}

pub fn run() {
    let app = tauri::Builder::default()
        .manage(JobRunner::new())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            run_split,
            run_verify,
            run_merge,
            cancel_operation
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && window.label() == "main"
            {
                let runner = window.state::<JobRunner>();
                apply_shutdown_event(
                    &runner,
                    ShutdownTarget::CloseWindow,
                    || api.prevent_close(),
                    || {
                        let _ = window.app_handle().emit("cancelling-on-close", ());
                    },
                );
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building Chunker");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            let runner = app_handle.state::<JobRunner>();
            apply_shutdown_event(
                &runner,
                ShutdownTarget::ExitApp,
                || api.prevent_exit(),
                || {
                    let _ = app_handle.emit("cancelling-on-close", ());
                },
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::fs::File;
    use std::io::Write;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use crate::error::GuiError;
    use crate::runner::{
        GuiOperation, JobRunner, ProgressPayload, ProgressSink, ShutdownDecision, ShutdownTarget,
        execute_split_with_guard,
    };

    use super::{ChannelProgressSink, apply_shutdown_event, run_worker_with_completion};

    #[derive(Default)]
    struct FakeMainThreadDispatcher {
        callbacks: RefCell<VecDeque<Box<dyn FnOnce() + Send>>>,
    }

    impl FakeMainThreadDispatcher {
        fn push(&self, cb: Box<dyn FnOnce() + Send>) {
            self.callbacks.borrow_mut().push_back(cb);
        }

        fn flush(&self) -> usize {
            let mut ran = 0usize;
            while let Some(cb) = self.callbacks.borrow_mut().pop_front() {
                cb();
                ran += 1;
            }
            ran
        }

        fn pending_len(&self) -> usize {
            self.callbacks.borrow().len()
        }
    }

    #[test]
    fn queued_quit_survives_later_close_and_executes_once_after_cleanup() {
        let runner = JobRunner::new();
        let dispatcher = Rc::new(FakeMainThreadDispatcher::default());
        let events = Rc::new(RefCell::new(Vec::<&'static str>::new()));

        let guard = runner.begin_job().expect("admit active job");
        let token = guard.cancel_token();

        // Native ExitRequested runs on the main thread, cancels the job, prevents immediate exit,
        // and records Pending(ExitApp). Notice delivery is not scheduled yet.
        let decision = apply_shutdown_event(
            &runner,
            ShutdownTarget::ExitApp,
            || events.borrow_mut().push("prevent_exit"),
            || events.borrow_mut().push("emit_cancelling_on_close"),
        );
        assert_eq!(decision, ShutdownDecision::DeferAndCancel);
        assert!(token.load(Ordering::Acquire));

        let dispatcher_sched = Arc::new(std::sync::Mutex::new(
            VecDeque::<Box<dyn FnOnce() + Send>>::new(),
        ));
        let sched_ref = Arc::clone(&dispatcher_sched);
        let destroy_calls = Arc::new(AtomicUsize::new(0));
        let exit_calls = Arc::new(AtomicUsize::new(0));
        let destroy_clone = Arc::clone(&destroy_calls);
        let exit_clone = Arc::clone(&exit_calls);
        let cleanup_ran = Arc::new(AtomicBool::new(false));
        let cleanup_flag = Arc::clone(&cleanup_ran);

        // Simulate worker running cleanup guard, finishing while native handler still holds flow,
        // and scheduling completion on main thread after JobGuard drops.
        let result = run_worker_with_completion(
            guard,
            runner.clone(),
            |g| {
                assert!(g.cancel_token().load(Ordering::Acquire));
                cleanup_flag.store(true, Ordering::Release);
                Ok::<_, GuiError>(())
            },
            move |cb| sched_ref.lock().unwrap().push_back(cb),
            move || {
                destroy_clone.fetch_add(1, Ordering::AcqRel);
            },
            move || {
                exit_clone.fetch_add(1, Ordering::AcqRel);
            },
        );
        assert!(result.is_ok());
        assert!(cleanup_ran.load(Ordering::Acquire));
        assert_eq!(dispatcher_sched.lock().unwrap().len(), 1);
        assert_eq!(exit_calls.load(Ordering::Acquire), 0);
        assert_eq!(destroy_calls.load(Ordering::Acquire), 0);

        // Before the scheduled main-thread callback fires, a later Window Close arrives:
        // CloseWindow proceeds without retiring the queued ExitApp.
        let close_decision = apply_shutdown_event(
            &runner,
            ShutdownTarget::CloseWindow,
            || events.borrow_mut().push("unexpected_prevent_close"),
            || events.borrow_mut().push("unexpected_emit_on_proceed"),
        );
        assert_eq!(close_decision, ShutdownDecision::ProceedNow);
        assert_eq!(
            *events.borrow(),
            vec!["prevent_exit", "emit_cancelling_on_close"]
        );
        assert!(runner.close_on_finish());

        // Drain into local dispatcher and flush: queued Quit executes exactly once even though window closed.
        while let Some(cb) = dispatcher_sched.lock().unwrap().pop_front() {
            dispatcher.push(cb);
        }
        assert_eq!(dispatcher.flush(), 1);
        assert_eq!(exit_calls.load(Ordering::Acquire), 1);
        assert_eq!(destroy_calls.load(Ordering::Acquire), 0);
        assert!(!runner.close_on_finish());

        // Second flush / delivery attempt invokes exit zero additional times.
        assert_eq!(dispatcher.pending_len(), 0);
        assert_eq!(runner.take_pending_shutdown(), None);
        assert_eq!(exit_calls.load(Ordering::Acquire), 1);
    }

    #[test]
    fn queued_shutdown_completes_on_cancellation_and_unwind_without_panicking_when_loop_stopped() {
        // 1. Cancellation path schedules CloseWindow once after cleanup.
        let runner_cancel = JobRunner::new();
        let guard_cancel = runner_cancel.begin_job().expect("admit cancelled job");
        assert_eq!(
            runner_cancel.request_shutdown(ShutdownTarget::CloseWindow),
            ShutdownDecision::DeferAndCancel
        );
        let queue_cancel = Arc::new(std::sync::Mutex::new(
            VecDeque::<Box<dyn FnOnce() + Send>>::new(),
        ));
        let queue_cancel_ref = Arc::clone(&queue_cancel);
        let destroy_calls = Arc::new(AtomicUsize::new(0));
        let exit_calls = Arc::new(AtomicUsize::new(0));
        let destroy_clone = Arc::clone(&destroy_calls);
        let exit_clone = Arc::clone(&exit_calls);

        let err = run_worker_with_completion(
            guard_cancel,
            runner_cancel.clone(),
            |_| Err::<(), GuiError>(GuiError::cancelled()),
            move |cb| queue_cancel_ref.lock().unwrap().push_back(cb),
            move || {
                destroy_clone.fetch_add(1, Ordering::AcqRel);
            },
            move || {
                exit_clone.fetch_add(1, Ordering::AcqRel);
            },
        )
        .expect_err("cancelled work propagates error");
        assert_eq!(err.code, "Cancelled");
        while let Some(cb) = queue_cancel.lock().unwrap().pop_front() {
            cb();
        }
        assert_eq!(destroy_calls.load(Ordering::Acquire), 1);
        assert_eq!(exit_calls.load(Ordering::Acquire), 0);
        assert_eq!(runner_cancel.take_pending_shutdown(), None);

        // 2. Panic unwind path drops guard first, still schedules ExitApp, and delivers once.
        let runner_panic = JobRunner::new();
        let guard_panic = runner_panic.begin_job().expect("admit panicking job");
        assert_eq!(
            runner_panic.request_shutdown(ShutdownTarget::ExitApp),
            ShutdownDecision::DeferAndCancel
        );
        let queue_panic = Arc::new(std::sync::Mutex::new(
            VecDeque::<Box<dyn FnOnce() + Send>>::new(),
        ));
        let queue_panic_ref = Arc::clone(&queue_panic);
        let panic_destroy = Arc::new(AtomicUsize::new(0));
        let panic_exit = Arc::new(AtomicUsize::new(0));
        let panic_destroy_clone = Arc::clone(&panic_destroy);
        let panic_exit_clone = Arc::clone(&panic_exit);
        let runner_for_panic = runner_panic.clone();

        let caught = catch_unwind(AssertUnwindSafe(move || {
            let _ = run_worker_with_completion(
                guard_panic,
                runner_for_panic,
                |_| -> Result<(), GuiError> { panic!("simulated worker failure") },
                move |cb| queue_panic_ref.lock().unwrap().push_back(cb),
                move || {
                    panic_destroy_clone.fetch_add(1, Ordering::AcqRel);
                },
                move || {
                    panic_exit_clone.fetch_add(1, Ordering::AcqRel);
                },
            );
        }));
        assert!(caught.is_err());
        assert_eq!(panic_exit.load(Ordering::Acquire), 0);
        while let Some(cb) = queue_panic.lock().unwrap().pop_front() {
            cb();
        }
        assert_eq!(panic_exit.load(Ordering::Acquire), 1);
        assert_eq!(panic_destroy.load(Ordering::Acquire), 0);

        // 3. Stopped event loop during scheduling/drop does not double-panic during cleanup.
        let runner_stopped = JobRunner::new();
        let guard_stopped = runner_stopped.begin_job().expect("admit stopped loop job");
        let stopped_res = run_worker_with_completion(
            guard_stopped,
            runner_stopped.clone(),
            |_| Ok::<_, GuiError>(42),
            |_cb| { /* stopped event loop drops callback without panicking */ },
            || {},
            || {},
        );
        assert_eq!(stopped_res.unwrap(), 42);
        let next = runner_stopped
            .begin_job()
            .expect("guard still released after stopped-loop schedule");
        drop(next);
    }

    #[test]
    fn closed_progress_channel_does_not_panic_or_skip_cleanup() {
        let send_attempts = Rc::new(RefCell::new(0usize));
        let attempts_ref = Rc::clone(&send_attempts);
        let mut sink = ChannelProgressSink::new(move |_payload: ProgressPayload| {
            *attempts_ref.borrow_mut() += 1;
            Err::<(), &str>("webview channel closed")
        });

        sink.emit(ProgressPayload {
            operation: GuiOperation::Split,
            current_chunk: 0,
            total_chunks: 1,
            bytes_processed: 512,
            total_bytes: 1024,
        });
        assert_eq!(*send_attempts.borrow(), 1);

        // Also run a real core operation through the failing channel sink and prove cleanup/slot release.
        let temp = tempfile::tempdir().unwrap();
        let src = temp.path().join("channel_closed.bin");
        let mut f = File::create(&src).unwrap();
        f.write_all(&vec![0xAB; 1024 * 1024]).unwrap();
        f.sync_all().unwrap();

        let runner = JobRunner::new();
        let guard = runner
            .begin_job()
            .expect("admit split with failing channel");
        let split_res = execute_split_with_guard(&guard, &src, Some(temp.path()), 1, &mut sink)
            .expect("closed progress channel must not abort or panic split");
        assert_eq!(
            split_res.bundle_path,
            temp.path().join("channel_closed.bin.chunks")
        );
        drop(guard);

        let next = runner
            .begin_job()
            .expect("slot must release normally after closed channel");
        drop(next);
    }

    #[test]
    fn worker_completion_waits_for_running_native_shutdown_handler() {
        let runner = JobRunner::new();
        let guard = runner.begin_job().expect("admit active job");
        let events = Rc::new(RefCell::new(Vec::<&'static str>::new()));
        let queued = Arc::new(std::sync::Mutex::new(
            VecDeque::<Box<dyn FnOnce() + Send>>::new(),
        ));
        let destroy_calls = Arc::new(AtomicUsize::new(0));
        let exit_calls = Arc::new(AtomicUsize::new(0));
        let cleanup_ran = Arc::new(AtomicBool::new(false));

        let mut worker_guard = Some(guard);
        let events_in_prevent = Rc::clone(&events);
        let runner_in_prevent = runner.clone();
        let queued_in_prevent = Arc::clone(&queued);
        let destroy_in_prevent = Arc::clone(&destroy_calls);
        let exit_in_prevent = Arc::clone(&exit_calls);
        let cleanup_in_prevent = Arc::clone(&cleanup_ran);

        let events_in_emit = Rc::clone(&events);

        let decision = apply_shutdown_event(
            &runner,
            ShutdownTarget::ExitApp,
            move || {
                events_in_prevent.borrow_mut().push("prevent_exit_entered");
                let guard = worker_guard.take().expect("worker guard available");
                let queue_ref = Arc::clone(&queued_in_prevent);
                let destroy_ref = Arc::clone(&destroy_in_prevent);
                let exit_ref = Arc::clone(&exit_in_prevent);
                let cleanup_ref = Arc::clone(&cleanup_in_prevent);

                // Worker finishes cleanup and schedules completion while native ExitRequested
                // handler is still executing (before prevent returns and before emit runs).
                let res = run_worker_with_completion(
                    guard,
                    runner_in_prevent.clone(),
                    move |g| {
                        assert!(g.cancel_token().load(Ordering::Acquire));
                        cleanup_ref.store(true, Ordering::Release);
                        Ok::<_, GuiError>(())
                    },
                    move |cb| {
                        queue_ref.lock().unwrap().push_back(cb);
                    },
                    move || {
                        destroy_ref.fetch_add(1, Ordering::AcqRel);
                    },
                    move || {
                        exit_ref.fetch_add(1, Ordering::AcqRel);
                    },
                );
                assert!(res.is_ok());
                assert!(cleanup_in_prevent.load(Ordering::Acquire));
                assert_eq!(
                    exit_in_prevent.load(Ordering::Acquire),
                    0,
                    "exit must not run while native shutdown handler is still executing"
                );
                assert_eq!(destroy_in_prevent.load(Ordering::Acquire), 0);
                assert_eq!(queued_in_prevent.lock().unwrap().len(), 1);
                assert!(runner_in_prevent.close_on_finish());
                events_in_prevent.borrow_mut().push("prevent_exit_done");
            },
            move || {
                events_in_emit.borrow_mut().push("emit_cancelling_on_close");
            },
        );

        assert_eq!(decision, ShutdownDecision::DeferAndCancel);
        assert_eq!(
            *events.borrow(),
            vec![
                "prevent_exit_entered",
                "prevent_exit_done",
                "emit_cancelling_on_close",
            ]
        );
        assert_eq!(queued.lock().unwrap().len(), 1);
        assert_eq!(exit_calls.load(Ordering::Acquire), 0);
        assert_eq!(destroy_calls.load(Ordering::Acquire), 0);
        assert!(runner.close_on_finish());

        // Drain the dispatcher callback on the main thread after native handler finishes.
        let mut drained = 0usize;
        while let Some(cb) = queued.lock().unwrap().pop_front() {
            cb();
            drained += 1;
        }
        assert_eq!(drained, 1);
        assert_eq!(exit_calls.load(Ordering::Acquire), 1);
        assert_eq!(destroy_calls.load(Ordering::Acquire), 0);
        assert!(!runner.close_on_finish());

        // Second drain / pending check adds zero calls.
        assert_eq!(queued.lock().unwrap().len(), 0);
        assert_eq!(runner.take_pending_shutdown(), None);
        assert_eq!(exit_calls.load(Ordering::Acquire), 1);
    }
}
