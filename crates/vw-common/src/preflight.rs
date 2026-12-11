use serde::Serialize;
use tracing::{error, info, warn};

#[derive(Debug, Clone, Serialize)]
pub struct PreflightCheck {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Default, Serialize)]
pub struct PreflightReport {
    pub component: String,
    pub uid: u32,
    pub gid: u32,
    pub checks: Vec<PreflightCheck>,
}

impl PreflightReport {
    pub fn new(component: impl Into<String>) -> Self {
        let (uid, gid) = crate::logging::current_uid_gid();
        Self {
            component: component.into(),
            uid,
            gid,
            checks: Vec::new(),
        }
    }

    pub fn pass(&mut self, name: impl Into<String>, detail: impl Into<String>) {
        self.checks.push(PreflightCheck {
            name: name.into(),
            status: CheckStatus::Ok,
            detail: detail.into(),
            remediation: None,
        });
    }

    pub fn warn(
        &mut self,
        name: impl Into<String>,
        detail: impl Into<String>,
        remediation: impl Into<String>,
    ) {
        self.checks.push(PreflightCheck {
            name: name.into(),
            status: CheckStatus::Warn,
            detail: detail.into(),
            remediation: Some(remediation.into()),
        });
    }

    pub fn fail(
        &mut self,
        name: impl Into<String>,
        detail: impl Into<String>,
        remediation: impl Into<String>,
    ) {
        self.checks.push(PreflightCheck {
            name: name.into(),
            status: CheckStatus::Fail,
            detail: detail.into(),
            remediation: Some(remediation.into()),
        });
    }

    pub fn has_failures(&self) -> bool {
        self.checks.iter().any(|c| c.status == CheckStatus::Fail)
    }

    pub fn log_summary(&self) {
        info!(
            component = %self.component,
            uid = self.uid,
            gid = self.gid,
            total_checks = self.checks.len(),
            "preflight diagnostic report"
        );
        for c in &self.checks {
            match c.status {
                CheckStatus::Ok => {
                    info!(check = %c.name, detail = %c.detail, "preflight OK");
                }
                CheckStatus::Warn => {
                    warn!(
                        check = %c.name,
                        detail = %c.detail,
                        remediation = c.remediation.as_deref().unwrap_or(""),
                        "preflight WARN"
                    );
                }
                CheckStatus::Fail => {
                    error!(
                        check = %c.name,
                        detail = %c.detail,
                        remediation = c.remediation.as_deref().unwrap_or(""),
                        "preflight FAIL"
                    );
                }
            }
        }
    }
}
