//! icongen: renders `ui\assets\icon.svg` into the multi-size `app\icons\icon.ico`.
//!
//! Run it from the repo root after a change to the SVG, then rebuild the app:
//!
//! ```text
//! cargo run -p icongen --release
//! cargo run -p icongen --release -- <in.svg> <out.ico>
//! ```
//!
//! The sizes are 16, 24, 32, 48, 64, 128 and 256 px. The output depends only on the SVG and the
//! pinned resvg and ico versions, so the same input gives the same bytes.

use std::path::PathBuf;
use std::process::ExitCode;

use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{Options, Tree};

const SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

fn render(tree: &Tree, size: u32) -> Result<ico::IconImage, String> {
    let mut pixmap = Pixmap::new(size, size).ok_or("cannot allocate the pixmap")?;
    let svg = tree.size();
    let scale = (size as f32 / svg.width()).min(size as f32 / svg.height());
    resvg::render(
        tree,
        Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    // tiny-skia keeps premultiplied alpha; the ICO wants straight RGBA.
    let rgba: Vec<u8> = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    Ok(ico::IconImage::from_rgba_data(size, size, rgba))
}

fn run() -> Result<PathBuf, String> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    let mut args = std::env::args_os().skip(1);
    let input = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("ui").join("assets").join("icon.svg"));
    let output = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("app").join("icons").join("icon.ico"));

    let data = std::fs::read(&input).map_err(|e| format!("{}: {e}", input.display()))?;
    let tree = Tree::from_data(&data, &Options::default()).map_err(|e| format!("svg: {e}"))?;
    let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
    for size in SIZES {
        let image = render(&tree, size)?;
        let entry = ico::IconDirEntry::encode(&image).map_err(|e| format!("encode {size}: {e}"))?;
        dir.add_entry(entry);
    }
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let mut bytes = Vec::new();
    dir.write(&mut bytes).map_err(|e| format!("write: {e}"))?;
    std::fs::write(&output, bytes).map_err(|e| format!("{}: {e}", output.display()))?;
    Ok(output)
}

fn main() -> ExitCode {
    match run() {
        Ok(out) => {
            println!("wrote {}", out.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}
