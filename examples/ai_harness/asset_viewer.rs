//! Minimal 3-point-lit neutral studio viewer used by `bevy_asset` (`action: "inspect"`)
//! to load any `.glb` via `ai.spawn_gltf`, auto-frame its AABB, and capture a 2x2 contact sheet.
//!
//! Run with:
//! `cargo run --example ai_asset_viewer --features ai_harness`

use bevy::prelude::*;

fn main() {
    App::new()
        .insert_resource(ClearColor(Color::srgb(0.14, 0.16, 0.20)))
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "Bevy AI Asset Viewer".into(),
                resolution: (960, 720).into(),
                ..default()
            }),
            ..default()
        }))
        .add_systems(Startup, setup_studio)
        .run();
}

fn setup_studio(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    // Studio camera (repositioned automatically by `ai.camera_frame_entity`)
    commands.spawn((
        Name::new("StudioCamera"),
        Camera3d::default(),
        Transform::from_xyz(3.0, 2.5, 4.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    // Key light
    commands.spawn((
        Name::new("KeyLight"),
        DirectionalLight {
            illuminance: 14_000.0,
            shadow_maps_enabled: true,
            ..default()
        },
        Transform::from_xyz(6.0, 8.0, 6.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    // Fill light
    commands.spawn((
        Name::new("FillLight"),
        DirectionalLight {
            color: Color::srgb(0.80, 0.88, 1.0),
            illuminance: 4_500.0,
            shadow_maps_enabled: false,
            ..default()
        },
        Transform::from_xyz(-6.0, 4.0, 3.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    // Rim light
    commands.spawn((
        Name::new("RimLight"),
        DirectionalLight {
            color: Color::srgb(1.0, 0.94, 0.86),
            illuminance: 5_000.0,
            shadow_maps_enabled: false,
            ..default()
        },
        Transform::from_xyz(0.0, 5.0, -7.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    // Subtle matte studio floor slightly below y=0 to avoid z-fighting with ground-aligned assets
    commands.spawn((
        Name::new("StudioFloor"),
        Mesh3d(meshes.add(Plane3d::default().mesh().size(40.0, 40.0))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::srgb(0.18, 0.20, 0.24),
            perceptual_roughness: 0.92,
            ..default()
        })),
        Transform::from_xyz(0.0, -0.005, 0.0),
    ));
}
