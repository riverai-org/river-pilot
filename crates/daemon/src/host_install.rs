//! The installer Settings → Hosts runs through this daemon
//! (`river_pilot_core::host_install`): `install::check` and `install::install`,
//! the very steps `river-pilot daemon install <host>` prints, each change to them
//! handed to the window as `StepView`s instead of printed.

use std::{path::PathBuf, sync::Arc};

use anyhow::Result;
use river_pilot_core::{
    config::Config,
    host_install::{Show, Stoppable, Work},
};
use serde_json::{Value, json};

use crate::{
    install::{INSTALL_STEPS, install_labels},
    ssh::Target,
    steps::Steps,
};

type Targets = dyn Fn(&str) -> Result<Target> + Send + Sync;
type Binaries = dyn Fn() -> Result<PathBuf> + Send + Sync;

pub struct Installer {
    target: Arc<Targets>,
    binaries: Arc<Binaries>,
    /// Whether the builds it installs are this published desktop's own
    /// (`install::Guard::ThisDesktop`).
    published: bool,
}

impl Installer {
    /// This machine's: a host is reached as its links reach it
    /// (`Target::for_host`), with the daemon builds its app carries
    /// (`install::binaries`).
    pub fn new() -> Self {
        Self {
            published: crate::install::bundled_builds_published(),
            ..Self::with(Target::for_host, crate::install::binaries)
        }
    }

    /// An installer that reaches each host through `target` and installs
    /// the builds in `binaries`.
    pub fn with(
        target: impl Fn(&str) -> Result<Target> + Send + Sync + 'static,
        binaries: impl Fn() -> Result<PathBuf> + Send + Sync + 'static,
    ) -> Self {
        Self {
            target: Arc::new(target),
            binaries: Arc::new(binaries),
            published: false,
        }
    }

    /// This installer, for a desktop that `published` or not (a
    /// development build, as `with` makes).
    pub fn published(self, published: bool) -> Self {
        Self { published, ..self }
    }
}

impl Default for Installer {
    fn default() -> Self {
        Self::new()
    }
}

impl river_pilot_core::host_install::Installer for Installer {
    fn check(&self, host: &str, show: Show) -> Work {
        let (host, target, binaries) =
            (host.to_owned(), self.target.clone(), self.binaries.clone());
        Box::pin(async move {
            let (target, binaries) = (target(&host)?, binaries()?);
            let [connecting, ..] = install_labels(&host);
            let steps = view(1, &[connecting], show);
            let found = crate::install::check(&target, &binaries, &steps).await?;
            Ok(serde_json::to_value(found)?)
        })
    }

    fn install(&self, host: &str, config: Config, show: Show, stoppable: Arc<Stoppable>) -> Work {
        let (host, target, binaries) =
            (host.to_owned(), self.target.clone(), self.binaries.clone());
        let guard = crate::install::Guard::ThisDesktop {
            published: self.published,
        };
        Box::pin(async move {
            let (target, binaries) = (target(&host)?, binaries()?);
            let steps = view(INSTALL_STEPS, &install_labels(&host), show);
            let installed = crate::install::install_stoppable(
                &target, &binaries, &config, guard, &steps, &stoppable,
            )
            .await?;
            Ok(json!({
                "platform": installed.platform,
                "build": installed.hash,
                "uploaded": installed.uploaded,
                "configWritten": installed.config_written,
                "hostId": installed.host_id,
                "status": installed.status,
            }))
        })
    }
}

/// Steps that hand each change to `show`.
fn view(total: usize, planned: &[String], show: Show) -> Steps {
    Steps::view(
        total,
        planned,
        Box::new(move |steps| show(serde_json::to_value(steps).unwrap_or(Value::Null))),
    )
}
