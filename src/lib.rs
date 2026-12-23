mod git;
mod manual;
mod model;
mod scanner;
mod settings;
mod store;
mod ui;
mod views;

use openidea_plugin::{Invocation, Plugin, register_plugin};

pub struct Main {
    pub state: views::ViewState,
}

impl Default for Main {
    fn default() -> Self {
        Self { state: views::ViewState::Loading }
    }
}

impl Plugin for Main {
    fn run_command(&mut self, id: &str, ctx: &Invocation, _arg: Option<&str>) -> Result<Option<String>, openidea_plugin::Error> {
        views::handle_command(self, id, ctx)
    }
}

register_plugin!(Main, views);
