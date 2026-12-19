//! Gameplay systems shared by the windowed game and deterministic tests.

use bevy::prelude::*;

#[derive(Resource, Reflect, Default, Debug)]
#[reflect(Resource)]
pub struct GameStats {
    pub ticks: u64,
}

pub struct GameplayPlugin;

impl Plugin for GameplayPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<GameStats>()
            .register_type::<GameStats>()
            .add_systems(FixedUpdate, tick_game);
    }
}

fn tick_game(mut stats: ResMut<GameStats>) {
    stats.ticks += 1;
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ai_harness::test_app::AiTestApp;

    #[test]
    fn fixed_updates_run_without_a_window() {
        let mut app = AiTestApp::new();
        app.add_plugin(GameplayPlugin).step_frames(11);
        assert_eq!(app.world().resource::<GameStats>().ticks, 10);
    }

    #[test]
    fn harness_handles_keyboard_input_without_a_window() {
        #[derive(Resource, Default)]
        struct HeldFrames(u32);

        let mut app = AiTestApp::new();
        app.app_mut().init_resource::<HeldFrames>().add_systems(
            Update,
            |input: Res<ButtonInput<KeyCode>>, mut held: ResMut<HeldFrames>| {
                if input.pressed(KeyCode::Space) {
                    held.0 += 1;
                }
            },
        );
        app.tap_key(KeyCode::Space, 2);
        assert_eq!(app.world().resource::<HeldFrames>().0, 2);
    }
}
