//! Audit trail for mutating operations: an `Intent` record before, the outcome after.

use tracing::error;
use whiter_audit::{AuditDraft, AuditOutcome};

use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::telemetry::TelemetryEvent;
use crate::{ACTION_LOGIN, AppState, RequestMeta};

/// An operation whose `Intent` record has been committed. Dropping it without calling
/// [`AuditScope::finish`] (for example on a panic) leaves the `Intent` as the only trace.
#[must_use]
pub(crate) struct AuditScope {
    state: AppState,
    draft: AuditDraft,
}

impl AuditScope {
    /// Commits the `Intent` record. The operation must not run if this fails.
    pub(crate) fn begin(
        state: &AppState,
        auth: &AuthContext,
        project_id: &str,
        action: &str,
        target: &str,
    ) -> Result<Self, ApiError> {
        let draft = draft(auth, project_id, action, target, AuditOutcome::Intent);
        state.append_audit(draft.clone())?;
        Ok(Self {
            state: state.clone(),
            draft,
        })
    }

    pub(crate) fn node(&self) -> &str {
        &self.state.node
    }

    pub(crate) fn draft(&self) -> &AuditDraft {
        &self.draft
    }

    /// Marks the outcome record as covered by a consumed or granted JIT approval.
    pub(crate) fn mark_jit_approved(&mut self) {
        self.draft.jit_approved = true;
    }

    /// Records how the operation ended and passes its result through.
    pub(crate) fn finish<T>(mut self, result: Result<T, ApiError>) -> Result<T, ApiError> {
        self.draft.outcome = match &result {
            Ok(_) => AuditOutcome::Succeeded,
            Err(
                ApiError::Forbidden(_)
                | ApiError::Unauthorized(_)
                | ApiError::JitApprovalRequired(_),
            ) => AuditOutcome::Denied,
            Err(_) => AuditOutcome::Failed,
        };
        self.state.append_audit_or_log(self.draft);
        result
    }
}

impl AppState {
    /// Commits a signed audit record and announces it to connected administrators.
    pub(crate) fn append_audit(&self, draft: AuditDraft) -> Result<(), ApiError> {
        let record = self.audit.record_event(draft)?;
        self.forward_audit(&record);
        let _ = self.telemetry_tx.send(TelemetryEvent::AuditAppended {
            sequence: record.sequence,
            actor: record.actor,
            project_id: record.project_id,
            action: record.action,
            target: record.target,
            jit_approved: record.jit_approved,
            outcome: record.outcome,
        });
        Ok(())
    }

    /// For records about something that already happened: failing the request would misreport it.
    fn append_audit_or_log(&self, draft: AuditDraft) {
        let summary = format!("{} on {} by {}", draft.action, draft.target, draft.actor);
        let request_id = draft.request_id.clone();
        if let Err(err) = self.append_audit(draft) {
            error!(?request_id, %summary, error = %err, "failed to record audit outcome");
        }
    }

    /// Records a `Denied` event if `check` failed and passes the result through.
    pub(crate) fn audit_denial<T>(
        &self,
        auth: &AuthContext,
        project_id: &str,
        action: &str,
        target: &str,
        check: Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        if check.is_err() {
            self.append_audit_or_log(draft(
                auth,
                project_id,
                action,
                target,
                AuditOutcome::Denied,
            ));
        }
        check
    }

    /// A failed login only logs an unavailable audit log, a successful one must be recorded.
    pub(crate) fn audit_login(
        &self,
        username: &str,
        request: &RequestMeta,
        via_mcp: bool,
        succeeded: bool,
    ) -> Result<(), ApiError> {
        let draft = AuditDraft {
            actor: username.to_owned(),
            project_id: "*".to_owned(),
            action: ACTION_LOGIN.to_owned(),
            target: format!("user/{username}"),
            via_mcp,
            jit_approved: false,
            outcome: if succeeded {
                AuditOutcome::Succeeded
            } else {
                AuditOutcome::Failed
            },
            request_id: Some(request.request_id.clone()),
            source_ip: request.source_ip(),
        };
        if succeeded {
            self.append_audit(draft)
        } else {
            self.append_audit_or_log(draft);
            Ok(())
        }
    }
}

fn draft(
    auth: &AuthContext,
    project_id: &str,
    action: &str,
    target: &str,
    outcome: AuditOutcome,
) -> AuditDraft {
    AuditDraft {
        actor: auth.username.clone(),
        project_id: project_id.to_owned(),
        action: action.to_owned(),
        target: target.to_owned(),
        via_mcp: auth.via_mcp,
        jit_approved: false,
        outcome,
        request_id: Some(auth.request.request_id.clone()),
        source_ip: auth.request.source_ip(),
    }
}
