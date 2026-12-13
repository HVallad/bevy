//! 3D + UI verification sandbox for `bevy_ai_harness` and `bevy-ai-mcp`.
//!
//! Run with:
//! `cargo run --example ai_harness_sandbox --features ai_harness`

use bevy::{
    prelude::*,
    ui_widgets::{Activate, Button, observe},
};

#[derive(Resource, Reflect, Default, Debug)]
#[reflect(Resource)]
struct SandboxStats {
    spawned_cubes: u32,
}

#[derive(Component, Reflect, Debug)]
#[reflect(Component)]
struct SpinSpeed(f32);

#[derive(Component)]
struct CounterText;

fn main() {
    App::new()
        .add_plugins(DefaultPlugins)
        .init_resource::<SandboxStats>()
        .register_type::<SandboxStats>()
        .register_type::<SpinSpeed>()
        .add_systems(Startup, setup)
        .add_systems(Update, spin_cubes)
        .run();
}

fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    // 3D Camera
    commands.spawn((
        Name::new("MainCamera"),
        Camera3d::default(),
        Transform::from_xyz(-4.5, 4.0, 7.0).looking_at(Vec3::new(0.0, 0.6, 0.0), Vec3::Y),
    ));

    // Sun light
    commands.spawn((
        Name::new("SunLight"),
        DirectionalLight {
            illuminance: 12_000.0,
            shadow_maps_enabled: true,
            ..default()
        },
        Transform::from_xyz(5.0, 9.0, 5.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    // Ground plane
    commands.spawn((
        Name::new("GroundPlane"),
        Mesh3d(meshes.add(Plane3d::default().mesh().size(12.0, 12.0))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::srgb(0.22, 0.25, 0.28),
            perceptual_roughness: 0.85,
            ..default()
        })),
    ));

    // Hero spinning cube
    commands.spawn((
        Name::new("HeroCube"),
        SpinSpeed(0.8),
        Mesh3d(meshes.add(Cuboid::new(1.2, 1.2, 1.2))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::srgb(0.25, 0.62, 0.92),
            metallic: 0.15,
            perceptual_roughness: 0.35,
            ..default()
        })),
        Transform::from_xyz(0.0, 0.8, 0.0),
    ));

    // Reference sphere
    commands.spawn((
        Name::new("AccentSphere"),
        Mesh3d(meshes.add(Sphere::new(0.55))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::srgb(0.95, 0.48, 0.22),
            perceptual_roughness: 0.25,
            ..default()
        })),
        Transform::from_xyz(2.2, 0.55, -0.5),
    ));

    // HUD overlay with clickable button + counter readout
    commands.spawn((
        Name::new("HudRoot"),
        Node {
            width: percent(100),
            height: percent(100),
            padding: UiRect::all(px(16)),
            flex_direction: FlexDirection::Column,
            row_gap: px(12),
            align_items: AlignItems::FlexStart,
            ..default()
        },
        children![
            (
                Name::new("SpawnCubeButton"),
                Button,
                Node {
                    width: px(180),
                    height: px(48),
                    justify_content: JustifyContent::Center,
                    align_items: AlignItems::Center,
                    border: UiRect::all(px(2)),
                    ..default()
                },
                BackgroundColor(Color::srgb(0.18, 0.45, 0.78)),
                BorderColor::all(Color::WHITE),
                observe(on_spawn_cube_clicked),
                children![(
                    Name::new("SpawnCubeLabel"),
                    Text::new("Spawn Cube"),
                    TextFont {
                        font_size: FontSize::Px(20.0),
                        ..default()
                    },
                    TextColor(Color::WHITE),
                )],
            ),
            (
                Name::new("CounterText"),
                CounterText,
                Text::new("Spawned: 0"),
                TextFont {
                    font_size: FontSize::Px(22.0),
                    ..default()
                },
                TextColor(Color::WHITE),
            ),
        ],
    ));
}

fn on_spawn_cube_clicked(
    _activate: On<Activate>,
    mut commands: Commands,
    mut stats: ResMut<SandboxStats>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut counter_q: Query<&mut Text, With<CounterText>>,
) {
    stats.spawned_cubes += 1;
    let idx = stats.spawned_cubes;
    let x = -3.0 + ((idx as f32) * 1.1) % 6.0;
    let z = -2.0 + (((idx / 5) as f32) * 1.2);

    commands.spawn((
        Name::new(format!("SpawnedCube_{idx}")),
        SpinSpeed(1.2),
        Mesh3d(meshes.add(Cuboid::new(0.7, 0.7, 0.7))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::srgb(0.32, 0.85, 0.45),
            perceptual_roughness: 0.4,
            ..default()
        })),
        Transform::from_xyz(x, 0.35, z),
    ));

    for mut text in &mut counter_q {
        text.0 = format!("Spawned: {idx}");
    }
    info!("SpawnCubeButton activated -> spawned_cubes={idx}");
}

fn spin_cubes(time: Res<Time>, mut query: Query<(&SpinSpeed, &mut Transform)>) {
    for (speed, mut transform) in &mut query {
        transform.rotate_y(speed.0 * time.delta_secs());
    }
}
