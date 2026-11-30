use super::*;
use crate::navigation_applications::NavigationApplication;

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
            NavigationApplication::JsonFormatter => self.add_json_formatter_tab(window, cx),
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

    /// 内置工具在新标签页打开；扩展工具走扩展卡片自己的入口。
    pub(crate) fn open_navigation_application_in_new_tab(
        &mut self,
        application: NavigationApplication,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match application {
            NavigationApplication::JsonFormatter => {
                self.add_json_formatter_tab(window, cx);
            }
            _ => self.activate_navigation_application(application, window, cx),
        }
    }
}
