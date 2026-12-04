use serde::Deserialize;
use slint::ComponentHandle;
use std::fs::File;
use std::io::{self, BufRead, BufWriter, Write};
use std::path::PathBuf;

slint::include_modules!();

#[derive(Deserialize)]
struct Render {
    kind: String,
    state: String,
    dark: bool,
    #[serde(default)]
    structural: bool,
    width: u32,
    height: u32,
    surface: [u8; 3],
    text: String,
    label: String,
    placeholder: String,
    checked: bool,
    read_only: bool,
    adjustment: [f32; 18],
    out: PathBuf,
}

fn frame(window: &Preview, input: Render) -> Result<(), Box<dyn std::error::Error>> {
    window.set_kind(input.kind.into());
    window.set_visual_state(input.state.into());
    window.set_dark(input.dark);
    window.set_structural(input.structural);
    window.set_text(input.text.into());
    window.set_label(input.label.into());
    window.set_placeholder(input.placeholder.into());
    window.set_checked(input.checked);
    window.set_read_only(input.read_only);
    let [r, g, b] = input.surface;
    window.set_surface(slint::Color::from_rgb_u8(r, g, b));
    let [
        left,
        top,
        font_size,
        radius,
        right,
        bottom,
        letter_spacing,
        line_height,
        stroke_width,
        input_x,
        input_y,
        label_x,
        label_y,
        label_size,
        label_gap,
        icon_size,
        icon_x,
        icon_y,
    ] = input.adjustment;
    window.set_adjustment(DeskAdjustment {
        left,
        top,
        font_size,
        radius,
        right,
        bottom,
        letter_spacing,
        line_height,
        stroke_width,
        input_x,
        input_y,
        label_x,
        label_y,
        label_size,
        label_gap,
        icon_size,
        icon_x,
        icon_y,
    });
    window
        .window()
        .set_size(slint::PhysicalSize::new(input.width, input.height));
    let image = window.window().take_snapshot()?;
    if (image.width(), image.height()) != (input.width, input.height) {
        return Err("preview window and oracle crop dimensions differ".into());
    }
    let mut encoder = png::Encoder::new(
        BufWriter::new(File::create(input.out)?),
        image.width(),
        image.height(),
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(image.as_bytes())?;
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    std::env::set_var("SLINT_BACKEND", "headless");
    std::env::set_var("SLINT_SCALE_FACTOR", "1");
    let window = Preview::new()?;
    window.window().set_size(slint::PhysicalSize::new(300, 100));
    window.show()?;
    for line in io::stdin().lock().lines() {
        frame(&window, serde_json::from_str(&line?)?)?;
        println!("rendered");
        io::stdout().flush()?;
    }
    Ok(())
}
