//! Pictures of the interface, for looking at rather than for comparing.

// Rust guideline compliant 2026-10-07

use std::path::Path;
use std::time::Instant;

use vello::Scene;
use vello::kurbo::{Affine, Point, Size};
use vello::peniko::Color;
use vivido::display::renderer::SceneRenderer;
use vivido::display::window::RenderSource;
use winit::dpi::PhysicalSize;

use super::theme::Appearance;
use super::{Action, Interface, PATIENCE, sample};
use crate::chat::{Absent, View};
use crate::client::wire::AgentStatus;
use crate::model::Model;

const SIZE: Size = Size::new(1080.0, 700.0);
const SCALE: f64 = 2.0;

fn picture(name: &str, ui: &mut Interface, model: &Model) {
    let start = Instant::now();
    let mut inner = Scene::new();
    // The first pass lays out what the second one hovers over; both see a patient user.
    ui.paint(&mut inner, model, SIZE, start);
    inner.reset();
    ui.paint(&mut inner, model, SIZE, start + PATIENCE);
    let mut scene = Scene::new();
    scene.append(&inner, Some(Affine::scale(SCALE)));

    let size = PhysicalSize::new((SIZE.width * SCALE) as u32, (SIZE.height * SCALE) as u32);
    let mut renderer = SceneRenderer::new(RenderSource::Offscreen, size, false).unwrap();
    renderer.render(&scene, Color::BLACK).unwrap();
    let capture = renderer.begin_screenshot().unwrap();
    let pixels = loop {
        if let Some(pixels) = renderer.poll_screenshot(&capture).unwrap() {
            break pixels;
        }
        std::thread::yield_now();
    };
    let row = pixels.width as usize * 4;
    let bytes = pixels
        .bytes
        .chunks(pixels.padded_bytes_per_row as usize)
        .flat_map(|line| &line[..row])
        .copied()
        .collect::<Vec<_>>();
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/gallery");
    std::fs::create_dir_all(&directory).unwrap();
    image::save_buffer(
        directory.join(format!("{name}.png")),
        &bytes,
        pixels.width,
        pixels.height,
        image::ColorType::Rgba8,
    )
    .unwrap();
}

#[test]
#[ignore = "needs a GPU and writes pictures to target/gallery for someone to look at"]
fn gallery() {
    for dark in [true, false] {
        let tone = if dark { "dark" } else { "light" };
        let ui = || {
            let mut ui = Interface::new();
            ui.appearance = if dark {
                Appearance::Dark
            } else {
                Appearance::Light
            };
            ui
        };
        let view = View::Open {
            items: sample::conversation(),
            earlier: true,
        };

        let mut following = Interface::new();
        following.dark = dark;
        picture(&format!("empty-{tone}"), &mut following, &sample::empty());
        picture(&format!("old-{tone}"), &mut ui(), &sample::too_old());
        let mut naming = ui();
        let mut model = sample::closed();
        naming.act(Action::NameSession, &mut model, Instant::now());
        naming.act(Action::CreateSession, &mut model, Instant::now());
        naming.pointer = Some(Point::new(120.0, 300.0));
        picture(&format!("closed-{tone}"), &mut naming, &model);
        picture(&format!("terminal-{tone}"), &mut ui(), &sample::model());

        let mut model = sample::networked();
        model.toggle(&sample::here("api"));
        let mut servers = ui();
        servers.pointer = Some(Point::new(120.0, 255.0));
        picture(&format!("servers-{tone}"), &mut servers, &model);
        let mut adding = ui();
        adding.act(Action::NameServer, &mut model, Instant::now());
        picture(&format!("connect-{tone}"), &mut adding, &model);

        let mut model = sample::model();
        sample::chatting(&mut model, AgentStatus::Idle, view.clone());
        let mut chat = ui();
        chat.act(Action::FocusComposer, &mut model, Instant::now());
        chat.follow_chat(&model);
        chat.paste(
            &model,
            "Now do the same for the profile page.\nAnd add a test.",
        );
        chat.act(Action::Fold(4), &mut model, Instant::now());
        chat.pointer = Some(Point::new(700.0, 420.0));
        picture(&format!("chat-{tone}"), &mut chat, &model);

        let mut model = sample::model();
        sample::chatting(&mut model, AgentStatus::Blocked, view);
        let mut hidden = ui();
        hidden.act(Action::ToggleSidebar, &mut model, Instant::now());
        picture(&format!("blocked-{tone}"), &mut hidden, &model);

        let mut model = sample::model();
        sample::chatting(
            &mut model,
            AgentStatus::Idle,
            View::Absent(Absent::NotReported),
        );
        picture(&format!("absent-{tone}"), &mut ui(), &model);
    }
}
