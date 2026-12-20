mod actions;
mod pane_tab_transfer;
mod pane_tool;
mod render;
mod split_model;
mod tab_content;
mod tab_drag;
mod view;

#[cfg(test)]
mod tests;

pub use split_model::{
    RemoteDesktopPaneId, RemoteDesktopSplitId, RemoteDesktopSplitNode, RemoteDesktopSplitTree,
};
pub use view::{RemoteDesktopWorkspace, RemoteDesktopWorkspaceConfig};
