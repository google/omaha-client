// Copyright 2019 The Fuchsia Authors
//
// Licensed under a BSD-style license <LICENSE-BSD>, Apache License, Version 2.0
// <LICENSE-APACHE or https://www.apache.org/licenses/LICENSE-2.0>, or the MIT
// license <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your option.
// This file may not be copied, modified, or distributed except according to
// those terms.

use super::*;
use crate::{
    cup_ecdsa::RequestMetadata,
    protocol::response::{OmahaStatus, Response, UpdateCheck},
    request_builder::RequestParams,
};
use futures::future::LocalBoxFuture;
use futures::prelude::*;
use thiserror::Error;

/// This is the collection of Errors that can occur during the installation of an update.
///
/// This is a placeholder stub implementation.
///
#[derive(Debug, Error, Eq, PartialEq)]
pub enum StubInstallErrors {
    #[error("Stub Installer Failure")]
    Failed,
}

/// A stub implementation of the Install Plan.
///
#[derive(Debug, Default)]
pub struct StubPlan {
    app_count: usize,
}

impl Plan for StubPlan {
    fn id(&self) -> String {
        String::new()
    }
}

/// The Installer is responsible for performing (or triggering) the installation of the update
/// that's referred to by the InstallPlan.
///
#[derive(Debug, Default)]
pub struct StubInstaller {
    pub should_fail: bool,
}

impl Installer for StubInstaller {
    type InstallPlan = StubPlan;
    type Error = StubInstallErrors;
    type InstallResult = ();

    /// Perform the installation as given by the install plan (as parsed form the Omaha server
    /// response).  If given, provide progress via the observer, and a final finished or Error
    /// indication via the Future.
    fn perform_install(
        &mut self,
        install_plan: &StubPlan,
        _observer: Option<&dyn ProgressObserver>,
    ) -> LocalBoxFuture<'_, (Self::InstallResult, Vec<AppInstallResult<Self::Error>>)> {
        let results = (0..install_plan.app_count)
            .map(|_| {
                if self.should_fail {
                    AppInstallResult::Failed(StubInstallErrors::Failed)
                } else {
                    AppInstallResult::Installed
                }
            })
            .collect();
        future::ready(((), results)).boxed_local()
    }

    fn perform_reboot(&mut self) -> LocalBoxFuture<'_, Result<(), anyhow::Error>> {
        future::ready(Ok(())).boxed_local()
    }

    fn try_create_install_plan<'a>(
        &'a self,
        _request_params: &'a RequestParams,
        _request_metadata: Option<&'a RequestMetadata>,
        response: &'a Response,
        _response_bytes: Vec<u8>,
        _ecdsa_signature: Option<Vec<u8>>,
    ) -> LocalBoxFuture<'a, Result<Self::InstallPlan, Self::Error>> {
        if response.protocol_version != "3.0" {
            future::ready(Err(StubInstallErrors::Failed)).boxed_local()
        } else {
            let app_count = response
                .apps
                .iter()
                .filter(|app| {
                    matches!(app.update_check, Some(UpdateCheck { status: OmahaStatus::Ok, .. }))
                })
                .count();
            future::ready(Ok(StubPlan { app_count })).boxed_local()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::response::App;
    use assert_matches::assert_matches;
    use futures::executor::block_on;

    #[test]
    fn test_stub_installer_matches_update_count() {
        block_on(async {
            let response = Response {
                protocol_version: "3.0".to_string(),
                apps: vec![
                    App {
                        update_check: Some(UpdateCheck::ok(["http://example.com/"])),
                        ..App::default()
                    },
                    App { update_check: Some(UpdateCheck::no_update()), ..App::default() },
                    App {
                        update_check: Some(UpdateCheck::ok(["http://example.com/"])),
                        ..App::default()
                    },
                ],
                ..Response::default()
            };

            let mut installer = StubInstaller { should_fail: false };
            let plan = installer
                .try_create_install_plan(&RequestParams::default(), None, &response, vec![], None)
                .await
                .unwrap();
            let ((), results) = installer.perform_install(&plan, None).await;
            assert_matches!(
                results.as_slice(),
                [AppInstallResult::Installed, AppInstallResult::Installed]
            );

            let mut failing_installer = StubInstaller { should_fail: true };
            let ((), results) = failing_installer.perform_install(&plan, None).await;
            assert_matches!(
                results.as_slice(),
                [
                    AppInstallResult::Failed(StubInstallErrors::Failed),
                    AppInstallResult::Failed(StubInstallErrors::Failed),
                ]
            );
        });
    }
}
