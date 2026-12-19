//! Game assembly and visual systems for `{{GAME_NAME}}`.

use bevy::prelude::*;
pub use {{GAME_NAME}}_gameplay::{GameStats, GameplayPlugin};

/// Core gameplay plugin (logic + optional 3D scene setup).
pub struct GamePlugin {
    /// Set `false` in pure ECS unit tests that do not initialize rendering/assets.
    pub with_visuals: bool,
}

impl Default for GamePlugin {
    fn default() -> Self {
        Self { with_visuals: true }
    }
}

impl Plugin for GamePlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(GameplayPlugin);

        if self.with_visuals {
            app.add_systems(Startup, setup_scene);
        }
    }
}

fn setup_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    commands.spawn((
        Name::new("MainCamera"),
        Camera3d::default(),
        Transform::from_xyz(-4.0, 3.5, 6.5).looking_at(Vec3::new(0.0, 0.5, 0.0), Vec3::Y),
    ));

    commands.spawn((
        Name::new("SunLight"),
        DirectionalLight {
            illuminance: 12_000.0,
            shadow_maps_enabled: true,
            ..default()
        },
        Transform::from_xyz(5.0, 9.0, 5.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    commands.spawn((
        Name::new("Ground"),
        Mesh3d(meshes.add(Plane3d::default().mesh().size(12.0, 12.0))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::srgb(0.24, 0.27, 0.30),
            perceptual_roughness: 0.85,
            ..default()
        })),
    ));

    commands.spawn((
        Name::new("PlayerPlaceholder"),
        Mesh3d(meshes.add(Cuboid::new(1.0, 1.0, 1.0))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::srgb(0.30, 0.65, 0.92),
            perceptual_roughness: 0.35,
            ..default()
        })),
        Transform::from_xyz(0.0, 0.5, 0.0),
    ));
}
