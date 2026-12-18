use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::live::utc_now_iso;
use crate::scheduled::{
    SCHEDULED_FETCH_CONCURRENCY, SCHEDULED_FETCH_WINDOW_SIZE, SCHEDULED_MAX_TIMEOUT_SKIPS,
    SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS, SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS,
};
#[cfg(test)]
use crate::scheduled_fetch::ScheduledResponse;
use crate::scheduled_fetch::SourceBudgets;

pub(crate) type Now = Arc<dyn Fn() -> u64 + Send + Sync>;
pub(crate) type Sleeper = Arc<dyn Fn(u64) + Send + Sync>;
type SharedScheduledContext = Arc<Mutex<ScheduledContext>>;

pub(crate) struct ScheduledContext {
    pub(crate) token: String,
    pub(crate) request_budget: usize,
    pub(crate) wall_clock_budget_secs: u64,
    pub(crate) requests: usize,
    pub(crate) source_budgets: SourceBudgets,
    pub(crate) hf_requests: usize,
    pub(crate) github_requests: usize,
    pub(crate) menagerie_requests: usize,
    pub(crate) started_at: u64,
    pub(crate) now: Now,
    pub(crate) sleep: Sleeper,
    pub(crate) retrieved_at: String,
    pub(crate) last_headers: Vec<(String, String)>,
    pub(crate) fatal_error: Option<String>,
    pub(crate) retry_not_before: u64,
    pub(crate) timeout_skips: usize,
    pub(crate) transient_transport_skips: usize,
    pub(crate) unavailable_item_skips: usize,
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

impl ScheduledContext {
    pub(crate) fn production(
        token: String,
        request_budget: usize,
        source_budgets: SourceBudgets,
    ) -> Self {
        let now = unix_seconds();
        Self {
            token,
            request_budget,
            wall_clock_budget_secs: crate::scheduled::SCHEDULED_WALL_CLOCK_BUDGET,
            requests: 0,
            source_budgets,
            hf_requests: 0,
            github_requests: 0,
            menagerie_requests: 0,
            started_at: now,
            now: Arc::new(unix_seconds),
            sleep: Arc::new(|seconds| std::thread::sleep(Duration::from_secs(seconds))),
            retrieved_at: utc_now_iso(),
            last_headers: Vec::new(),
            fatal_error: None,
            retry_not_before: now,
            timeout_skips: 0,
            transient_transport_skips: 0,
            unavailable_item_skips: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        token: &str,
        request_budget: usize,
        retrieved_at: &str,
        now: impl Fn() -> u64 + Send + Sync + 'static,
        sleep: impl Fn(u64) + Send + Sync + 'static,
    ) -> Self {
        Self::for_test_with_source_caps(
            token,
            request_budget,
            SourceBudgets::uniform(request_budget),
            retrieved_at,
            now,
            sleep,
        )
    }

    #[cfg(test)]
    pub(crate) fn for_test_with_source_caps(
        token: &str,
        request_budget: usize,
        source_budgets: SourceBudgets,
        retrieved_at: &str,
        now: impl Fn() -> u64 + Send + Sync + 'static,
        sleep: impl Fn(u64) + Send + Sync + 'static,
    ) -> Self {
        let started_at = now();
        Self {
            token: token.to_owned(),
            request_budget,
            wall_clock_budget_secs: crate::scheduled::SCHEDULED_WALL_CLOCK_BUDGET,
            requests: 0,
            source_budgets,
            hf_requests: 0,
            github_requests: 0,
            menagerie_requests: 0,
            started_at,
            now: Arc::new(now),
            sleep: Arc::new(sleep),
            retrieved_at: retrieved_at.to_owned(),
            last_headers: Vec::new(),
            fatal_error: None,
            retry_not_before: started_at,
            timeout_skips: 0,
            transient_transport_skips: 0,
            unavailable_item_skips: 0,
        }
    }
}

thread_local! {
    static SCHEDULED_CONTEXT: RefCell<Option<SharedScheduledContext>> =
        const { RefCell::new(None) };
}

pub(crate) struct ScheduledContextGuard {
    previous: Option<SharedScheduledContext>,
}

impl Drop for ScheduledContextGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SCHEDULED_CONTEXT.with(|context| {
            *context.borrow_mut() = previous;
        });
    }
}

fn install_shared_context(context: SharedScheduledContext) -> ScheduledContextGuard {
    let previous = SCHEDULED_CONTEXT.with(|slot| slot.replace(Some(context)));
    ScheduledContextGuard { previous }
}

pub(crate) fn install_scheduled_context(context: ScheduledContext) -> ScheduledContextGuard {
    install_shared_context(Arc::new(Mutex::new(context)))
}

pub(crate) fn with_scheduled_context<R>(
    apply: impl FnOnce(&mut ScheduledContext) -> R,
) -> Option<R> {
    let context = SCHEDULED_CONTEXT.with(|slot| slot.borrow().clone());
    context.map(|context| {
        let mut context = context.lock().expect("scheduled context mutex poisoned");
        apply(&mut context)
    })
}

pub(crate) fn scheduled_context_installed() -> bool {
    SCHEDULED_CONTEXT.with(|slot| slot.borrow().is_some())
}

#[cfg(test)]
type ScheduledResponseHook =
    Arc<dyn Fn(&str, bool) -> Result<ScheduledResponse, String> + Send + Sync>;

#[cfg(test)]
thread_local! {
    static SCHEDULED_RESPONSE_HOOK: RefCell<Option<ScheduledResponseHook>> =
        const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct ScheduledResponseHookGuard {
    previous: Option<ScheduledResponseHook>,
}

#[cfg(test)]
impl Drop for ScheduledResponseHookGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SCHEDULED_RESPONSE_HOOK.with(|hook| {
            *hook.borrow_mut() = previous;
        });
    }
}

#[cfg(test)]
fn install_shared_response_hook(hook: ScheduledResponseHook) -> ScheduledResponseHookGuard {
    let previous = SCHEDULED_RESPONSE_HOOK.with(|slot| slot.replace(Some(hook)));
    ScheduledResponseHookGuard { previous }
}

#[cfg(test)]
pub(crate) fn install_scheduled_response_hook(
    hook: impl Fn(&str, bool) -> Result<ScheduledResponse, String> + Send + Sync + 'static,
) -> ScheduledResponseHookGuard {
    install_shared_response_hook(Arc::new(hook))
}

#[cfg(test)]
pub(crate) fn scheduled_response(
    url: &str,
    sends_token: bool,
) -> Option<Result<ScheduledResponse, String>> {
    let hook = SCHEDULED_RESPONSE_HOOK.with(|slot| slot.borrow().clone());
    hook.map(|hook| hook(url, sends_token))
}

#[cfg(test)]
thread_local! {
    static SCHEDULED_FETCH_WINDOW_OVERRIDE: RefCell<Option<usize>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct ScheduledFetchWindowGuard {
    previous: Option<usize>,
}

#[cfg(test)]
impl Drop for ScheduledFetchWindowGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SCHEDULED_FETCH_WINDOW_OVERRIDE.with(|size| {
            *size.borrow_mut() = previous;
        });
    }
}

#[cfg(test)]
pub(crate) fn override_scheduled_fetch_window_size(size: usize) -> ScheduledFetchWindowGuard {
    assert!(size > 0, "scheduled fetch window size must be positive");
    let previous = SCHEDULED_FETCH_WINDOW_OVERRIDE.with(|slot| slot.replace(Some(size)));
    ScheduledFetchWindowGuard { previous }
}

#[cfg(test)]
thread_local! {
    static SCHEDULED_TIMEOUT_SKIP_CAP_OVERRIDE: RefCell<Option<usize>> =
        const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct ScheduledTimeoutSkipCapGuard {
    previous: Option<usize>,
}

#[cfg(test)]
impl Drop for ScheduledTimeoutSkipCapGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SCHEDULED_TIMEOUT_SKIP_CAP_OVERRIDE.with(|cap| {
            *cap.borrow_mut() = previous;
        });
    }
}

#[cfg(test)]
fn install_shared_timeout_skip_cap(cap: usize) -> ScheduledTimeoutSkipCapGuard {
    let previous = SCHEDULED_TIMEOUT_SKIP_CAP_OVERRIDE.with(|slot| slot.replace(Some(cap)));
    ScheduledTimeoutSkipCapGuard { previous }
}

#[cfg(test)]
pub(crate) fn override_scheduled_timeout_skip_cap(cap: usize) -> ScheduledTimeoutSkipCapGuard {
    assert!(cap > 0, "scheduled timeout-skip cap must be positive");
    SCHEDULED_TIMEOUT_SKIP_CAP_OVERRIDE.with(|slot| {
        let previous = slot.replace(Some(cap));
        ScheduledTimeoutSkipCapGuard { previous }
    })
}

#[cfg(test)]
thread_local! {
    static SCHEDULED_TRANSIENT_TRANSPORT_SKIP_CAP_OVERRIDE: RefCell<Option<usize>> =
        const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct ScheduledTransientTransportSkipCapGuard {
    previous: Option<usize>,
}

#[cfg(test)]
impl Drop for ScheduledTransientTransportSkipCapGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SCHEDULED_TRANSIENT_TRANSPORT_SKIP_CAP_OVERRIDE.with(|cap| {
            *cap.borrow_mut() = previous;
        });
    }
}

#[cfg(test)]
fn install_shared_transient_transport_skip_cap(
    cap: usize,
) -> ScheduledTransientTransportSkipCapGuard {
    let previous =
        SCHEDULED_TRANSIENT_TRANSPORT_SKIP_CAP_OVERRIDE.with(|slot| slot.replace(Some(cap)));
    ScheduledTransientTransportSkipCapGuard { previous }
}

#[cfg(test)]
pub(crate) fn override_scheduled_transient_transport_skip_cap(
    cap: usize,
) -> ScheduledTransientTransportSkipCapGuard {
    assert!(
        cap > 0,
        "scheduled transient-transport-skip cap must be positive"
    );
    SCHEDULED_TRANSIENT_TRANSPORT_SKIP_CAP_OVERRIDE.with(|slot| {
        let previous = slot.replace(Some(cap));
        ScheduledTransientTransportSkipCapGuard { previous }
    })
}

#[cfg(test)]
thread_local! {
    static SCHEDULED_UNAVAILABLE_ITEM_SKIP_CAP_OVERRIDE: RefCell<Option<usize>> =
        const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct ScheduledUnavailableItemSkipCapGuard {
    previous: Option<usize>,
}

#[cfg(test)]
impl Drop for ScheduledUnavailableItemSkipCapGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SCHEDULED_UNAVAILABLE_ITEM_SKIP_CAP_OVERRIDE.with(|cap| {
            *cap.borrow_mut() = previous;
        });
    }
}

#[cfg(test)]
fn install_shared_unavailable_item_skip_cap(cap: usize) -> ScheduledUnavailableItemSkipCapGuard {
    let previous =
        SCHEDULED_UNAVAILABLE_ITEM_SKIP_CAP_OVERRIDE.with(|slot| slot.replace(Some(cap)));
    ScheduledUnavailableItemSkipCapGuard { previous }
}

#[cfg(test)]
pub(crate) fn override_scheduled_unavailable_item_skip_cap(
    cap: usize,
) -> ScheduledUnavailableItemSkipCapGuard {
    assert!(
        cap > 0,
        "scheduled unavailable-item-skip cap must be positive"
    );
    SCHEDULED_UNAVAILABLE_ITEM_SKIP_CAP_OVERRIDE.with(|slot| {
        let previous = slot.replace(Some(cap));
        ScheduledUnavailableItemSkipCapGuard { previous }
    })
}

pub(crate) struct ScheduledWorker {
    context: Option<SharedScheduledContext>,
    #[cfg(test)]
    response_hook: Option<ScheduledResponseHook>,
    #[cfg(test)]
    timeout_skip_cap: Option<usize>,
    #[cfg(test)]
    transient_transport_skip_cap: Option<usize>,
    #[cfg(test)]
    unavailable_item_skip_cap: Option<usize>,
}

pub(crate) struct ScheduledWorkerGuard {
    #[cfg(test)]
    _response_hook: Option<ScheduledResponseHookGuard>,
    #[cfg(test)]
    _timeout_skip_cap: Option<ScheduledTimeoutSkipCapGuard>,
    #[cfg(test)]
    _transient_transport_skip_cap: Option<ScheduledTransientTransportSkipCapGuard>,
    #[cfg(test)]
    _unavailable_item_skip_cap: Option<ScheduledUnavailableItemSkipCapGuard>,
    _context: Option<ScheduledContextGuard>,
}

impl ScheduledWorker {
    fn current() -> Self {
        Self {
            context: SCHEDULED_CONTEXT.with(|slot| slot.borrow().clone()),
            #[cfg(test)]
            response_hook: SCHEDULED_RESPONSE_HOOK.with(|slot| slot.borrow().clone()),
            #[cfg(test)]
            timeout_skip_cap: SCHEDULED_TIMEOUT_SKIP_CAP_OVERRIDE.with(|slot| *slot.borrow()),
            #[cfg(test)]
            transient_transport_skip_cap: SCHEDULED_TRANSIENT_TRANSPORT_SKIP_CAP_OVERRIDE
                .with(|slot| *slot.borrow()),
            #[cfg(test)]
            unavailable_item_skip_cap: SCHEDULED_UNAVAILABLE_ITEM_SKIP_CAP_OVERRIDE
                .with(|slot| *slot.borrow()),
        }
    }

    fn install(&self) -> ScheduledWorkerGuard {
        #[cfg(test)]
        let response_hook = self.response_hook.clone().map(install_shared_response_hook);
        #[cfg(test)]
        let timeout_skip_cap = self.timeout_skip_cap.map(install_shared_timeout_skip_cap);
        #[cfg(test)]
        let transient_transport_skip_cap = self
            .transient_transport_skip_cap
            .map(install_shared_transient_transport_skip_cap);
        #[cfg(test)]
        let unavailable_item_skip_cap = self
            .unavailable_item_skip_cap
            .map(install_shared_unavailable_item_skip_cap);
        let context = self.context.clone().map(install_shared_context);
        ScheduledWorkerGuard {
            #[cfg(test)]
            _response_hook: response_hook,
            #[cfg(test)]
            _timeout_skip_cap: timeout_skip_cap,
            #[cfg(test)]
            _transient_transport_skip_cap: transient_transport_skip_cap,
            #[cfg(test)]
            _unavailable_item_skip_cap: unavailable_item_skip_cap,
            _context: context,
        }
    }
}

pub(crate) fn ordered_try_map<T, R, F>(
    items: &[T],
    concurrency: usize,
    work: F,
) -> Vec<Result<R, String>>
where
    T: Sync,
    R: Send,
    F: Fn(usize, &T) -> Result<R, String> + Sync,
{
    let concurrency = concurrency.max(1).min(items.len().max(1));
    if concurrency == 1 {
        let mut results = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let failed = work(index, item);
            let stop = failed.is_err();
            results.push(failed);
            if stop {
                break;
            }
        }
        return results;
    }

    let worker = ScheduledWorker::current();
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let slots: Vec<Mutex<Option<Result<R, String>>>> =
        (0..items.len()).map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..concurrency {
            let worker = &worker;
            let next = &next;
            let stop = &stop;
            let slots = &slots;
            let work = &work;
            scope.spawn(move || {
                let _guard = worker.install();
                loop {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= items.len() {
                        break;
                    }
                    let result = work(index, &items[index]);
                    if result.is_err() {
                        stop.store(true, Ordering::Release);
                    }
                    *slots[index]
                        .lock()
                        .expect("scheduled result mutex poisoned") = Some(result);
                }
            });
        }
    });

    let mut results: Vec<_> = slots
        .into_iter()
        .map(|slot| slot.into_inner().expect("scheduled result mutex poisoned"))
        .collect();
    // A wall-clock budget stop is graceful: sibling workers may already have
    // finished later items, so keep every finished slot in listing order and
    // drop only the slots that never ran. Any other error keeps the original
    // behaviour of stopping at the first failed item.
    let wall_clock_stop = results.iter().any(|result| {
        matches!(result, Some(Err(error)) if crate::scheduled_fetch::is_wall_clock_budget_error(error))
    });
    if wall_clock_stop {
        return results.into_iter().flatten().collect();
    }
    let result_len = results
        .iter()
        .position(|result| matches!(result, Some(Err(_))))
        .map_or(results.len(), |index| index + 1);
    results.truncate(result_len);
    results
        .into_iter()
        .map(|result| result.expect("an earlier scheduled item must have failed"))
        .collect()
}

pub(crate) fn scheduled_try_map<T, R, F>(items: &[T], work: F) -> Vec<Result<R, String>>
where
    T: Sync,
    R: Send,
    F: Fn(usize, &T) -> Result<R, String> + Sync,
{
    #[cfg(test)]
    let concurrency = if crate::live::fetch_hook_installed() {
        1
    } else {
        SCHEDULED_FETCH_CONCURRENCY
    };
    #[cfg(not(test))]
    let concurrency = SCHEDULED_FETCH_CONCURRENCY;
    ordered_try_map(items, concurrency, work)
}

#[cfg(test)]
pub(crate) fn scheduled_fetch_window_size() -> usize {
    SCHEDULED_FETCH_WINDOW_OVERRIDE
        .with(|size| size.borrow().unwrap_or(SCHEDULED_FETCH_WINDOW_SIZE))
}

#[cfg(not(test))]
pub(crate) fn scheduled_fetch_window_size() -> usize {
    SCHEDULED_FETCH_WINDOW_SIZE
}

#[cfg(test)]
pub(crate) fn scheduled_timeout_skip_cap() -> usize {
    SCHEDULED_TIMEOUT_SKIP_CAP_OVERRIDE
        .with(|cap| cap.borrow().unwrap_or(SCHEDULED_MAX_TIMEOUT_SKIPS))
}

#[cfg(not(test))]
pub(crate) fn scheduled_timeout_skip_cap() -> usize {
    SCHEDULED_MAX_TIMEOUT_SKIPS
}

#[cfg(test)]
pub(crate) fn scheduled_transient_transport_skip_cap() -> usize {
    SCHEDULED_TRANSIENT_TRANSPORT_SKIP_CAP_OVERRIDE.with(|cap| {
        cap.borrow()
            .unwrap_or(SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS)
    })
}

#[cfg(not(test))]
pub(crate) fn scheduled_transient_transport_skip_cap() -> usize {
    SCHEDULED_MAX_TRANSIENT_TRANSPORT_SKIPS
}

#[cfg(test)]
pub(crate) fn scheduled_unavailable_item_skip_cap() -> usize {
    SCHEDULED_UNAVAILABLE_ITEM_SKIP_CAP_OVERRIDE
        .with(|cap| cap.borrow().unwrap_or(SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS))
}

#[cfg(not(test))]
pub(crate) fn scheduled_unavailable_item_skip_cap() -> usize {
    SCHEDULED_MAX_UNAVAILABLE_ITEM_SKIPS
}

#[cfg(test)]
pub(crate) fn scheduled_try_for_each_window<T, R, F, A>(
    items: &[T],
    work: F,
    mut apply: A,
) -> Result<(), String>
where
    T: Sync,
    R: Send,
    F: Fn(usize, &T) -> Result<R, String> + Sync,
    A: FnMut(R) -> Result<(), String>,
{
    let window_size = scheduled_fetch_window_size();
    for (window_index, window) in items.chunks(window_size).enumerate() {
        let offset = window_index * window_size;
        let outcomes = scheduled_try_map(window, |index, item| work(offset + index, item));
        for outcome in outcomes {
            apply(outcome?)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_helper_restores_index_order_under_reversed_delays() {
        let items: Vec<usize> = (0..24).collect();
        let active = AtomicUsize::new(0);
        let max_active = AtomicUsize::new(0);
        let results = ordered_try_map(&items, 4, |index, item| {
            let in_flight = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_active.fetch_max(in_flight, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis((items.len() - index) as u64));
            active.fetch_sub(1, Ordering::SeqCst);
            Ok(index * 3 + item)
        });
        assert_eq!(
            results
                .into_iter()
                .collect::<Result<Vec<_>, _>>()
                .expect("all helper items succeed"),
            (0..24).map(|index| index * 4).collect::<Vec<_>>()
        );
        assert!(max_active.load(Ordering::SeqCst) > 1);
        assert!(max_active.load(Ordering::SeqCst) <= 4);
    }
}
