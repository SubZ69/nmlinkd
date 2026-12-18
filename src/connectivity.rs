use std::time::Duration;

use tokio::sync::Notify;
use tracing::debug;
use zbus::Connection;

use crate::mapping::{self, ProbeResult};
use crate::nm::signals::notify_global_state_changed;
use crate::state::SharedState;

/// Retry delays without full connectivity: 1, 2, 4, then 8 s until it's back.
const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(8);

/// Wakes `run_periodic` for an immediate probe.
static PROBE_NOW: Notify = Notify::const_new();

/// Plain HTTP: captive portals intercept it, HTTPS would just fail the handshake.
pub async fn probe(url: String, expected_body: String, timeout_secs: u64) -> ProbeResult {
    tokio::task::spawn_blocking(move || run(&url, &expected_body, timeout_secs))
        .await
        .unwrap_or(ProbeResult::Failed)
}

/// Matches NM's own `X-NetworkManager-Status: online` short-circuit check.
fn has_online_header(resp: &minreq::Response) -> bool {
    resp.headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("x-networkmanager-status") && v.trim() == "online")
}

fn run(url: &str, expected_body: &str, timeout_secs: u64) -> ProbeResult {
    let response = minreq::get(url)
        .with_timeout(timeout_secs)
        .with_follow_redirects(false)
        .send();

    match response {
        Ok(resp) if has_online_header(&resp) => ProbeResult::Full,
        Ok(resp) if expected_body.is_empty() && resp.status_code == 204 => ProbeResult::Full,
        Ok(resp)
            if expected_body.is_empty()
                && resp.status_code == 200
                && resp.as_str().is_ok_and(str::is_empty) =>
        {
            ProbeResult::Full
        }
        Ok(resp) if resp.status_code == 200 && resp.as_str().is_ok_and(|b| b == expected_body) => {
            ProbeResult::Full
        }
        Ok(resp) if resp.status_code == 200 || (300..400).contains(&resp.status_code) => {
            ProbeResult::Portal
        }
        Ok(resp) => {
            debug!(
                status = resp.status_code,
                "connectivity probe: unexpected status"
            );
            ProbeResult::Failed
        }
        Err(e) => {
            debug!("connectivity probe request failed: {e}");
            ProbeResult::Failed
        }
    }
}

/// Probe, update state, re-emit. No-op without a gateway or if checks are disabled.
async fn probe_and_notify(nm_conn: Connection, shared: SharedState) {
    let (url, expected_body, timeout_secs) = {
        let state = shared.read().await;
        if !state.connectivity_check_enabled || !mapping::state_has_gateway(state.global_state) {
            return;
        }
        (
            state.connectivity_check_uri.clone(),
            state.connectivity_check_response.clone(),
            state.connectivity_check_timeout_secs,
        )
    };

    let connectivity =
        mapping::probe_result_to_connectivity(probe(url, expected_body, timeout_secs).await);

    let global_state = {
        let mut state = shared.write().await;
        if !state.connectivity_check_enabled || !mapping::state_has_gateway(state.global_state) {
            return;
        }
        state.connectivity = connectivity;
        state.global_state = mapping::gateway_state_for_connectivity(connectivity);
        state.global_state
    };

    notify_global_state_changed(&nm_conn, &shared, global_state).await;
}

/// Trigger an immediate probe when transitioning into a gateway tier (`SITE`/`GLOBAL`).
pub fn trigger_on_global_transition(old_global: u32, new_global: u32) {
    if !mapping::state_has_gateway(old_global) && mapping::state_has_gateway(new_global) {
        PROBE_NOW.notify_one();
    }
}

/// Probe every `interval` with full connectivity (or no gateway), else retry quickly.
pub async fn run_periodic(nm_conn: Connection, shared: SharedState, interval: Duration) {
    let mut retry = RETRY_MIN;
    loop {
        probe_and_notify(nm_conn.clone(), shared.clone()).await;
        let failing = {
            let state = shared.read().await;
            mapping::state_has_gateway(state.global_state)
                && state.connectivity != mapping::nm_connectivity::FULL
        };
        let delay = if failing {
            let delay = retry.min(interval);
            retry = (retry * 2).min(RETRY_MAX);
            delay
        } else {
            retry = RETRY_MIN;
            interval
        };
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            () = PROBE_NOW.notified() => retry = RETRY_MIN,
        }
    }
}
