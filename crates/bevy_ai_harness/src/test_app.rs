//! Deterministic headless ECS test harness for unit and integration tests.
//!
//! Does not initialize `winit` or an OS window, so it safely runs on any test thread.

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use bevy_app::{App, Plugin};
use bevy_diagnostic::FrameCountPlugin;
use bevy_ecs::entity::Entity;
use bevy_ecs::name::Name;
use bevy_ecs::world::World;
use bevy_input::{ButtonInput, InputPlugin, keyboard::KeyCode};
use bevy_time::{Fixed, Time, TimePlugin, TimeUpdateStrategy};
use core::time::Duration;

/// Lightweight deterministic test runner for Bevy game logic.
///
/// Configures both [`TimeUpdateStrategy::ManualDuration`] and [`Time<Fixed>`] to the exact same
/// timestep so every [`step`](Self::step) runs one predictable fixed simulation tick.
pub struct AiTestApp {
    app: App,
    dt: Duration,
    steps: u64,
}

impl AiTestApp {
    /// Creates a new deterministic test app with a 60 Hz (`1/60s`) timestep.
    pub fn new() -> Self {
        Self::with_timestep(Duration::from_secs_f64(1.0 / 60.0))
    }

    /// Creates a new deterministic test app with an explicit fixed timestep `dt`.
    pub fn with_timestep(dt: Duration) -> Self {
        let mut app = App::new();
        app.add_plugins((TimePlugin, FrameCountPlugin, InputPlugin));
        app.insert_resource(TimeUpdateStrategy::ManualDuration(dt));
        app.insert_resource(Time::<Fixed>::from_duration(dt));
        Self { app, dt, steps: 0 }
    }

    /// Adds a plugin (for example, your game's `GamePlugin`) to the test app.
    pub fn add_plugin<P: Plugin>(&mut self, plugin: P) -> &mut Self {
        self.app.add_plugins(plugin);
        self
    }

    /// Borrows the underlying [`App`] for custom setup.
    pub fn app_mut(&mut self) -> &mut App {
        &mut self.app
    }

    /// Borrows the underlying [`World`].
    pub fn world(&self) -> &World {
        self.app.world()
    }

    /// Mutably borrows the underlying [`World`].
    pub fn world_mut(&mut self) -> &mut World {
        self.app.world_mut()
    }

    /// Returns the configured fixed timestep.
    pub fn timestep(&self) -> Duration {
        self.dt
    }

    /// Returns the total number of frames stepped so far.
    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// Runs a single deterministic frame update.
    pub fn step(&mut self) -> &mut Self {
        self.app.update();
        self.steps += 1;
        self
    }

    /// Runs `count` deterministic frame updates.
    pub fn step_frames(&mut self, count: u32) -> &mut Self {
        for _ in 0..count {
            self.step();
        }
        self
    }

    /// Presses a key in [`ButtonInput<KeyCode>`], steps `hold_frames`, then releases it and steps once.
    pub fn tap_key(&mut self, key: KeyCode, hold_frames: u32) -> &mut Self {
        self.app
            .world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(key);
        self.step_frames(hold_frames.max(1));
        self.app
            .world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(key);
        self.step()
    }

    /// Finds the first entity whose [`Name`] equals `name`.
    pub fn find_entity_named(&mut self, name: &str) -> Option<Entity> {
        let mut query = self.app.world_mut().query::<(Entity, &Name)>();
        query
            .iter(self.app.world())
            .find_map(|(entity, entity_name)| (entity_name.as_str() == name).then_some(entity))
    }

    /// Collects all entity names currently in the world.
    pub fn entity_names(&mut self) -> Vec<String> {
        let mut query = self.app.world_mut().query::<&Name>();
        query
            .iter(self.app.world())
            .map(|name| String::from(name.as_str()))
            .collect()
    }
}

impl Default for AiTestApp {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_app::FixedUpdate;
    use bevy_ecs::prelude::*;

    #[derive(Resource, Default)]
    struct FixedTicks(u32);

    fn count_fixed(mut ticks: ResMut<FixedTicks>) {
        ticks.0 += 1;
    }

    #[test]
    fn deterministic_stepping_matches_fixed_ticks() {
        let mut test_app = AiTestApp::new();
        test_app
            .app_mut()
            .init_resource::<FixedTicks>()
            .add_systems(FixedUpdate, count_fixed);

        // First frame initializes delta; subsequent frames advance exactly dt per update.
        test_app.step_frames(11);
        let ticks = test_app.world().resource::<FixedTicks>().0;
        assert_eq!(ticks, 10);
    }
}
