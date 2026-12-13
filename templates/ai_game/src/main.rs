use bevy::prelude::*;
use {{GAME_NAME}}::GamePlugin;

fn main() {
    App::new()
        .add_plugins(DefaultPlugins)
        .add_plugins(GamePlugin::default())
        .run();
}
