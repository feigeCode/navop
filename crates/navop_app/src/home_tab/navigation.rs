use super::*;
use crate::navigation_applications::NavigationApplication;

#[cfg(any(test, feature = "nsh-host"))]
pub(crate) const DEVELOPER_TOOLBOX_ID: &str = "com.navop.tools.developer-toolbox";

#[cfg(feature = "nsh-host")]
pub(crate) fn open_unified_json(
    window: &mut Window,
    cx: &mut Context<HomePage>,
    new_tab: bool,
) -> bool {
    #[cfg(feature = "nsh-host")]
    if extension_runtime::global_catalog(cx)
        .is_some_and(|catalog| catalog.shell_app(DEVELOPER_TOOLBOX_ID).is_some())
    {
        if new_tab {
            extension_view::open_shell_app_in_new_tab(
                DEVELOPER_TOOLBOX_ID,
                Some("json"),
                window,
                cx,
            );
        } else {
            extension_view::open_shell_app(DEVELOPER_TOOLBOX_ID, Some("json"), window, cx);
        }
        return true;
    }
    false
}

impl HomePage {
    pub(crate) fn activate_navigation_application(
        &mut self,
        application: NavigationApplication,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match application {
            NavigationApplication::AiWorkbench => self.add_ai_workbench_tab(window, cx),
            NavigationApplication::Monitor => {
                #[cfg(feature = "shell")]
                self.add_monitor_tab(window, cx);
            }
            NavigationApplication::Team => self.add_team_tab(window, cx),
            NavigationApplication::Notes => self.add_notes_tab(window, cx),
            NavigationApplication::Toolbox => self.add_toolbox_tab(window, cx),
            NavigationApplication::JsonFormatter => {
                #[cfg(feature = "nsh-host")]
                if open_unified_json(window, cx, false) {
                    return;
                }
                self.add_json_formatter_tab(window, cx);
            }
            NavigationApplication::SessionLogs => {
                let _ = app_kit::registry().open_tab(
                    &domain_api::TabIntent::SessionLogs,
                    TabOpenMode::Activate,
                    self,
                    window,
                    cx,
                );
            }
            NavigationApplication::CredentialVault => {
                self.add_credential_vault_tab(window, cx);
            }
            NavigationApplication::KnownHosts => {
                let _ = app_kit::registry().open_tab(
                    &domain_api::TabIntent::KnownHosts,
                    TabOpenMode::Activate,
                    self,
                    window,
                    cx,
                );
            }
            NavigationApplication::Extensions => {
                if crate::nsh_ui_available() {
                    self.add_extensions_tab(window, cx);
                }
            }
        }
    }
}
