mod git;
mod manual;
mod model;
mod recovery;
mod scanner;
mod settings;
mod store;
mod ui;
mod views;
mod workspace_file;

use openidea_plugin::{Invocation, Plugin, register_plugin};

pub struct Main {
    pub state: views::ViewState,
    /// When set, the next dialog `ready` opens in edit mode for this workspace.
    pub editing_workspace: Option<String>,
    /// Where an Add Project request came from while the hint dialog is open.
    pub pending_add: Option<views::PendingAdd>,
}

impl Default for Main {
    fn default() -> Self {
        Self { state: views::ViewState::Loading, editing_workspace: None, pending_add: None }
    }
}

impl Plugin for Main {
    fn run_command(&mut self, id: &str, ctx: &Invocation, _arg: Option<&str>) -> Result<Option<String>, openidea_plugin::Error> {
        views::handle_command(self, id, ctx)
    }
}

register_plugin!(Main, views);
