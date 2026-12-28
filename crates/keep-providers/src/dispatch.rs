use std::fmt;

#[derive(Clone, Debug, Default)]
pub struct DispatchPolicy {
    pub manifest_allows: bool,
    pub operator_allows: bool,
}

#[derive(Debug)]
pub struct DispatchPermit {
    run_label: String,
}

impl DispatchPermit {
    pub fn run_label(&self) -> &str {
        &self.run_label
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub struct DispatchRefused {
    pub reasons: Vec<String>,
}

impl fmt::Display for DispatchRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "model calls are disabled for this run:")?;
        for reason in &self.reasons {
            writeln!(f, "  - {reason}")?;
        }
        write!(
            f,
            "Remote model calls need `dispatch.allow_model_calls = true` in the manifest, \
             the `--allow-model-calls` flag, pinned models and non-zero budget caps. \
             Use `dry-run` or the mock providers to work offline."
        )
    }
}

impl DispatchPolicy {
    pub fn permit(
        &self,
        run_label: &str,
        config_problems: Vec<String>,
    ) -> Result<DispatchPermit, DispatchRefused> {
        let mut reasons = Vec::new();
        if !self.manifest_allows {
            reasons.push("the manifest does not set dispatch.allow_model_calls = true".into());
        }
        if !self.operator_allows {
            reasons.push("the --allow-model-calls flag was not passed".into());
        }
        reasons.extend(config_problems);
        if reasons.is_empty() {
            Ok(DispatchPermit {
                run_label: run_label.to_owned(),
            })
        } else {
            Err(DispatchRefused { reasons })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_is_refused_by_default_and_needs_both_switches() {
        let default = DispatchPolicy::default().permit("r", vec![]).unwrap_err();
        assert_eq!(default.reasons.len(), 2);

        let manifest_only = DispatchPolicy {
            manifest_allows: true,
            operator_allows: false,
        };
        assert!(manifest_only.permit("r", vec![]).is_err());

        let flag_only = DispatchPolicy {
            manifest_allows: false,
            operator_allows: true,
        };
        assert!(flag_only.permit("r", vec![]).is_err());

        let both = DispatchPolicy {
            manifest_allows: true,
            operator_allows: true,
        };
        let blocked = both
            .permit("r", vec!["answer model revision is not pinned".into()])
            .unwrap_err();
        assert!(blocked.to_string().contains("not pinned"));
        assert_eq!(both.permit("r", vec![]).unwrap().run_label(), "r");
    }
}
