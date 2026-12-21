use super::*;
use iced::Color;

#[test]
fn the_ink_ladder_mixes_white_in_dark_and_near_black_in_light() {
    shell_art::set_ground(shell_art::Ground::Navy);
    let dark_ground = shell_art::ground(true).ink_ground;
    let light_ground = shell_art::ground(false).ink_ground;
    // Dark mixes toward white: full alpha is white, no alpha is the ground itself.
    assert_eq!(roles::ink(true, 0.0), dark_ground);
    assert_eq!(roles::ink(true, 1.0), Color::WHITE);
    let half = roles::ink(true, 0.5);
    assert!(
        half.r > dark_ground.r && half.r < 1.0,
        "the ladder climbs toward white"
    );
    // Light mixes toward the 18-level ink, not pure black.
    assert_eq!(roles::ink(false, 0.0), light_ground);
    let ink = roles::ink(false, 1.0);
    for channel in [ink.r, ink.g, ink.b] {
        assert!(
            (channel - 18.0 / 255.0).abs() < 1e-6,
            "full ink is the 18-level grey, not {channel}"
        );
    }
    assert!(
        roles::ink(false, 0.5).r < light_ground.r,
        "the ladder darkens toward ink"
    );
    // A stronger step is visually stronger.
    assert!(roles::ink(true, 0.4).r < roles::ink(true, 1.0).r);
}

#[test]
fn the_roles_resolve_to_the_ground_the_user_picked() {
    shell_art::set_ground(shell_art::Ground::Navy);
    assert_eq!(roles::sidebar(true), shell_art::roles::NAVY_SIDEBAR);
    assert_eq!(roles::composer(true), shell_art::roles::NAVY_COMPOSER);
    // The stage is the ground's own base, carried at its mode's veil alpha.
    let stage = roles::stage(true);
    assert_eq!(
        (stage.r, stage.g, stage.b),
        (
            shell_art::ground(true).base.r,
            shell_art::ground(true).base.g,
            shell_art::ground(true).base.b
        )
    );
    assert!(
        (stage.a - 0.90).abs() < 1e-6,
        "dark stages at .90, not {}",
        stage.a
    );
    assert!(
        (roles::stage(false).a - 0.86).abs() < 1e-6,
        "light stages at .86"
    );

    // Picking a preset changes every role that reads the ground.
    shell_art::set_ground(shell_art::Ground::Plum);
    assert_eq!(
        roles::sidebar(true),
        shell_art::Ground::Plum.colors(true).sidebar
    );
    assert_ne!(roles::sidebar(true), shell_art::roles::NAVY_SIDEBAR);
    assert_eq!(
        roles::composer(false),
        shell_art::Ground::Plum.colors(false).card
    );
    assert_ne!(
        roles::stage(true).r,
        stage.r,
        "the stage follows the preset"
    );
    shell_art::set_ground(shell_art::Ground::Navy);
}

#[test]
fn over_lays_the_colour_on_the_sidebar_ground() {
    shell_art::set_ground(shell_art::Ground::Navy);
    let ground = shell_art::ground(true).sidebar;
    assert_eq!(
        roles::over(true, Color::WHITE, 0.0),
        ground,
        "no alpha is the sidebar itself"
    );
    assert_eq!(
        roles::over(true, Color::WHITE, 1.0),
        Color::WHITE,
        "full alpha is the colour"
    );
    let half = roles::over(true, Color::WHITE, 0.5);
    assert!(half.r > ground.r && half.r < 1.0);
    assert_eq!(half.a, 1.0, "the veil is resolved opaque, not translucent");
    // A different ground changes the mix.
    shell_art::set_ground(shell_art::Ground::Teal);
    assert_ne!(roles::over(true, Color::WHITE, 0.5), half);
    shell_art::set_ground(shell_art::Ground::Navy);
}

#[test]
fn the_rail_fills_step_away_from_the_canvas_and_clamp_their_index() {
    shell_art::set_ground(shell_art::Ground::Navy);
    let base = shell_art::ground(true).rail_base;
    // Step 0 is the plain fill, then each step is a stronger mix toward the mode's ink.
    assert_eq!(
        roles::rail_fill(true, 0),
        shell_art::mix(base, Color::WHITE, 0.04)
    );
    assert_eq!(
        roles::rail_fill(true, 1),
        shell_art::mix(base, Color::WHITE, 0.08)
    );
    assert_eq!(
        roles::rail_fill(true, 2),
        shell_art::mix(base, Color::WHITE, 0.12)
    );
    assert_eq!(
        roles::rail_fill(true, 9),
        roles::rail_fill(true, 2),
        "a step past the end clamps"
    );
    assert_ne!(
        roles::rail_fill(true, 0),
        roles::rail_fill(true, 2),
        "selected reads differently from idle"
    );
    // Light mixes toward black instead.
    let light = shell_art::ground(false).rail_base;
    assert_eq!(
        roles::rail_fill(false, 2),
        shell_art::mix(light, Color::BLACK, 0.12)
    );
    assert_ne!(roles::rail_fill(false, 2), roles::rail_fill(true, 2));
}

#[test]
fn the_status_inks_differ_between_the_modes() {
    for (name, dark, light) in [
        ("danger", roles::danger(true), roles::danger(false)),
        ("pending", roles::pending(true), roles::pending(false)),
        ("online", roles::online(true), roles::online(false)),
    ] {
        assert_ne!(dark, light, "{name} must not read the same in both modes");
    }
    assert_eq!(
        roles::pending(true),
        Color::from_rgb8(0xf2, 0x79, 0x00),
        "dark pending is the raw orange"
    );
    assert_eq!(roles::online(false), Color::from_rgba8(31, 138, 101, 1.0));
    assert_eq!(roles::danger(true), Color::from_rgb8(0xcc, 0x8a, 0x84));
}

#[test]
fn captions_are_uppercase_and_corners_only_round_the_sides_asked_for() {
    assert_eq!(caption("chats"), "CHATS");
    assert_eq!(caption("Live · agent"), "LIVE · AGENT");
    let leading = corners(true, false);
    assert_eq!(
        (leading.top_left, leading.bottom_left),
        (FRAME_RADIUS, FRAME_RADIUS)
    );
    assert_eq!((leading.top_right, leading.bottom_right), (0.0, 0.0));
    let trailing = corners(false, true);
    assert_eq!((trailing.top_left, trailing.bottom_left), (0.0, 0.0));
    assert_eq!(
        (trailing.top_right, trailing.bottom_right),
        (FRAME_RADIUS, FRAME_RADIUS)
    );
    let both = corners(true, true);
    assert_eq!(
        (both.top_left, both.top_right),
        (FRAME_RADIUS, FRAME_RADIUS)
    );
    assert!(both.top_left > 0.0 && both.bottom_right > 0.0);
}

#[test]
fn the_tray_opens_below_the_rail_at_its_settings_buttons() {
    // The anchor is the rail's width and the foot of the Settings button, not of the bell.
    assert_eq!(
        Mercury::tray_anchor(),
        (RAIL, 22.0 + 2.0 * (RAIL_BUTTON + RAIL_GAP))
    );
    let (x, y) = Mercury::tray_anchor();
    assert_eq!(x, 72.0);
    assert_eq!(y, 110.0);
    assert!(y > RAIL_BUTTON, "the tray clears the first buttons");
}
