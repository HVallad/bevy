use bevy::ai_harness::test_app::AiTestApp;
use {{GAME_NAME}}::{GamePlugin, GameStats};

#[test]
fn deterministic_fixed_update_advances_ticks() {
    let mut app = AiTestApp::new();
    app.add_plugin(GamePlugin {
        with_visuals: false,
    });
    app.step_frames(11);
    assert_eq!(app.world().resource::<GameStats>().ticks, 10);
}
