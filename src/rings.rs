//! The calls that are active right now.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, timeout};
use tracing::{error, info};
use uuid::Uuid;

use crate::App;
use crate::models::{RingConfig, RingEvent, Time};
use crate::sip::{CallResult, Control, SipClient};

pub struct ActiveCall {
    control: watch::Sender<Control>,
    state: Mutex<&'static str>,
    result: watch::Receiver<Option<CallResult>>,
}

impl ActiveCall {
    pub fn cancel(&self) {
        self.control.send_modify(|control| control.cancel = true);
    }

    /// Ring for this time from now on.
    pub fn extend(&self, seconds: f64) {
        let until = Instant::now() + duration(seconds);
        self.control
            .send_modify(|control| control.ring_until = Some(until));
    }

    /// Wait for the end of the call. None if it takes too long.
    pub async fn wait(&self, seconds: f64) -> Option<CallResult> {
        let mut result = self.result.clone();
        let result = timeout(duration(seconds), result.wait_for(Option::is_some)).await;
        result.ok()?.ok().and_then(|result| *result)
    }

    pub fn state(&self) -> &'static str {
        *lock(&self.state)
    }
}

fn duration(seconds: f64) -> Duration {
    Duration::try_from_secs_f64(seconds).unwrap_or_default()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

type Calls = Mutex<HashMap<Uuid, Arc<ActiveCall>>>;

#[derive(Default)]
pub struct RingManager {
    calls: Arc<Calls>,
}

/// Removes the call from the list, even if its task fails.
struct Registration {
    calls: Arc<Calls>,
    id: Uuid,
}

impl Drop for Registration {
    fn drop(&mut self) {
        lock(&self.calls).remove(&self.id);
    }
}

impl RingManager {
    pub fn get(&self, id: Uuid) -> Option<Arc<ActiveCall>> {
        lock(&self.calls).get(&id).cloned()
    }

    /// All active calls with their states.
    pub fn active(&self) -> HashMap<Uuid, &'static str> {
        lock(&self.calls)
            .iter()
            .map(|(id, call)| (*id, call.state()))
            .collect()
    }

    /// Start a call. None if this configuration rings already.
    pub fn start(
        &self,
        app: &Arc<App>,
        config: &RingConfig,
        seconds: f64,
        event: RingEvent,
    ) -> Option<Arc<ActiveCall>> {
        let (control, commands) = watch::channel(Control::default());
        let (done, result) = watch::channel(None);
        let call = Arc::new(ActiveCall {
            control,
            state: Mutex::new("starting"),
            result,
        });
        {
            let mut calls = lock(&self.calls);
            if calls.contains_key(&config.id) {
                return None;
            }
            calls.insert(config.id, call.clone());
        }
        let registration = Registration {
            calls: self.calls.clone(),
            id: config.id,
        };
        let client = SipClient {
            target_user: config.sip_user.clone(),
            target_host: config.sip_server.clone(),
            target_port: config.sip_port,
            caller_name: config.caller_name.clone(),
            caller_user: config.caller_user.clone(),
            local_port: config.local_port,
            advertised_host: app.settings.sip_host.clone(),
            invite_retransmit_interval: SipClient::RETRANSMIT,
        };
        let (app, running) = (app.clone(), call.clone());
        info!("Ring started for {} ({seconds:?}s)", config.name);
        tokio::spawn(async move {
            let on_state = |state| *lock(&running.state) = state;
            let result = client.ring(duration(seconds), commands, on_state).await;
            info!("Ring ended for {}: {result}", event.config_name);
            let saved = tokio::task::spawn_blocking(move || save(&app, event, result)).await;
            if let Err(e) = saved {
                error!("Failed to save the ring result: {e}");
            }
            drop(registration);
            done.send_replace(Some(result));
        });
        Some(call)
    }

    /// Stop all phones, so none rings on after SIPring has ended.
    pub async fn shutdown(&self, limit: Duration) {
        let calls: Vec<_> = lock(&self.calls).values().cloned().collect();
        calls.iter().for_each(|call| call.cancel());
        let end = Instant::now() + limit;
        for call in calls {
            call.wait(end.saturating_duration_since(Instant::now()).as_secs_f64())
                .await;
        }
    }
}

fn save(app: &App, mut event: RingEvent, result: CallResult) {
    if let Err(e) = app.configs.update_status(event.config_id, result.as_str()) {
        error!("Failed to update the ring status: {e}");
    }
    let now = Time::now();
    event.completed_at = Some(now);
    event.duration_actual = Some(now.seconds_since(event.timestamp));
    event.result = Some(result.to_string());
    if let Err(e) = app.events.append(&event) {
        error!("Failed to log the ring event: {e}");
    }
}
