//! Saves a diagram as a picture, and a design as DBML or SQL.

use std::{io::Cursor, path::Path};

use anyhow::{Context as _, Result, anyhow, ensure};
use gpui_kit::{
    component::{
        Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
    },
    *,
};

use crate::{
    diagram::{
        changes::create_all,
        drawing::Drawing,
        model::Design,
        picture::{self, frame, svg},
        sql::Dialect,
    },
    runtime, theme,
};

/// Each takes 4 bytes, twice while the file is made, so a picture needs at most 128 MB.
const MAX_PIXELS: f32 = 16_000_000.;
/// The renderer doubles every size by itself, for screens with fine pixels.
const RENDERER_SCALE: f32 = 2.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Svg,
    Png,
    Dbml,
    Sql,
}

impl Format {
    pub const ALL: [Self; 4] = [Self::Svg, Self::Png, Self::Dbml, Self::Sql];

    pub fn label(self) -> &'static str {
        match self {
            Self::Svg => "SVG",
            Self::Png => "PNG",
            Self::Dbml => "DBML",
            Self::Sql => "SQL",
        }
    }
}

pub struct Exported {
    pub name: String,
    pub drawing: Drawing,
    pub design: Design,
    pub text: String,
    /// What the SQL is for. None when Swale cannot write tables for the engine.
    pub dialect: Option<Dialect>,
}

struct File {
    bytes: Vec<u8>,
    /// What the person has to know about it.
    notice: Option<String>,
}

impl Exported {
    fn file(&self, format: Format, renderer: &SvgRenderer) -> Result<File> {
        let bytes = match format {
            Format::Svg => svg(&self.drawing, colors()).into_bytes(),
            Format::Png => return png(&self.drawing, renderer),
            Format::Dbml => self.text.clone().into_bytes(),
            Format::Sql => {
                let dialect = self.dialect.context(said!("Swale cannot write tables for this engine"))?;
                script(&create_all(&self.design, dialect)?).into_bytes()
            }
        };
        Ok(File { bytes, notice: None })
    }
}

/// Statements as a text that other tools can run.
pub fn script(statements: &[String]) -> String {
    statements.iter().map(|statement| format!("{statement};\n")).collect::<Vec<_>>().join("\n")
}

/// The picture looks like the window.
fn colors() -> &'static picture::Colors {
    if theme::is_light() { &picture::LIGHT } else { &picture::DARK }
}

/// How much smaller a picture of this size has to be. 1 when it fits.
fn scale_to_fit(width: f32, height: f32) -> f32 {
    let pixels = width * height * RENDERER_SCALE * RENDERER_SCALE;
    (MAX_PIXELS / pixels.max(1.)).sqrt().min(1.)
}

fn png(drawing: &Drawing, renderer: &SvgRenderer) -> Result<File> {
    let size = frame(drawing).context(said!("There is no table to draw"))?.size;
    let scale = scale_to_fit(size.width, size.height);
    let notice = (scale < 1.).then(|| {
        let percent = (scale * 100.).round();
        tr!(
            "The diagram is large, so the PNG has %{percent}% of its size. An SVG keeps every detail.",
            percent
        )
    });
    let picture = renderer.render_single_frame(svg(drawing, colors()).as_bytes(), scale)?;
    let size = picture.size(0);
    let mut pixels = picture.as_bytes(0).context(said!("The picture is empty"))?.to_vec();
    // The window wants blue first, a file wants red first.
    pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|[blue, _, red, _]| std::mem::swap(blue, red));
    let (width, height) = (u32::try_from(size.width.0)?, u32::try_from(size.height.0)?);
    let picture =
        image::RgbaImage::from_raw(width, height, pixels).context(said!("The picture is incomplete"))?;
    let mut file = Cursor::new(Vec::new());
    picture.write_to(&mut file, image::ImageFormat::Png)?;
    Ok(File { bytes: file.into_inner(), notice })
}

/// Asks where to, and writes the file.
pub fn export(exported: Exported, format: Format, window: &mut Window, cx: &mut App) {
    let folder = std::env::home_dir().unwrap_or_default();
    let file_name = format!("{}.{}", exported.name, format.label().to_lowercase());
    let chosen = cx.prompt_for_new_path(&folder, Some(&file_name));
    let renderer = cx.svg_renderer();
    window
        .spawn(cx, async move |cx| {
            // Err when the dialog went away, which is a no like any other.
            let Ok(chosen) = chosen.await else { return };
            let written = async {
                let Some(file) = chosen? else { return anyhow::Ok(None) };
                let target = file.clone();
                let work = move || {
                    let made = exported.file(format, &renderer)?;
                    write(&target, &made.bytes)?;
                    Ok(made.notice)
                };
                let notice = cx.update(|_, cx| runtime::spawn_blocking(cx, work))?.await?;
                Ok(Some((file, notice)))
            }
            .await;
            _ = cx.update(|window, cx| match written {
                Ok(None) => {}
                Ok(Some((file, notice))) => {
                    if let Some(notice) = notice {
                        window.push_notification(Notification::warning(notice), cx);
                    }
                    cx.reveal_path(&file);
                }
                Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
            });
        })
        .detach();
}

fn write(file: &Path, bytes: &[u8]) -> Result<()> {
    ensure!(!bytes.is_empty(), said!("There is nothing to write"));
    std::fs::write(file, bytes)
        .map_err(|error| anyhow!(said!("Could not write %{file}: %{error}", file = file.display(), error)))
}

pub fn export_menu<T: 'static>(
    view: WeakEntity<T>,
    action: fn(&mut T, Format, &mut Window, &mut Context<T>),
) -> impl IntoElement {
    let button = Button::new("export").ghost().small().label(tr!("Export")).dropdown_caret(true);
    button.dropdown_menu(move |menu, _, _| {
        Format::ALL.into_iter().fold(menu, |menu, format| {
            let view = view.clone();
            menu.item(PopupMenuItem::new(format.label()).on_click(move |_, window, cx| {
                _ = view.update(cx, |view, cx| action(view, format, window, cx));
            }))
        })
    })
}

#[cfg(test)]
mod tests {
    // Not everything, because gpui has a `test` of its own.
    use gpui_kit::TestAppContext;

    use super::{Dialect, Drawing, Exported, Format, MAX_PIXELS, RENDERER_SCALE, scale_to_fit};
    use crate::diagram::{dbml::read, store::Places};

    #[gpui_kit::test]
    fn each_format_gives_a_file(cx: &mut TestAppContext) {
        let text = "Table a {\n id int [pk]\n}\nTable b {\n id int [pk]\n a int [ref: > a.id]\n}";
        let design = read(text).unwrap().design;
        let exported = Exported {
            name: "shop".into(),
            drawing: Drawing::of_design(&design, &Places::new()),
            design,
            text: text.into(),
            dialect: Some(Dialect::Postgres),
        };
        let renderer = cx.update(|cx| cx.svg_renderer());
        let bytes = |format| exported.file(format, &renderer).unwrap().bytes;
        let picture = image::load_from_memory(&bytes(Format::Png)).unwrap().to_rgba8();
        assert!(picture.width() > 400, "{}", picture.width());
        assert_eq!(picture.get_pixel(0, 0).0, [0x12, 0x12, 0x12, 0xff]);
        assert!(bytes(Format::Svg).starts_with(b"<svg"));
        assert_eq!(bytes(Format::Dbml), text.as_bytes());
        let sql = String::from_utf8(bytes(Format::Sql)).unwrap();
        assert_eq!(sql.matches("CREATE TABLE").count(), 2, "{sql}");
    }
    #[gpui_kit::test]
    fn a_large_picture_shrinks_and_says_so(cx: &mut TestAppContext) {
        assert_eq!(scale_to_fit(800., 600.), 1.);
        let text: String = (0..300).map(|table| format!("Table t{table} {{\n id int [pk]\n}}\n")).collect();
        let drawing = Drawing::of_design(&read(&text).unwrap().design, &Places::new());
        let renderer = cx.update(|cx| cx.svg_renderer());
        let made = super::png(&drawing, &renderer).unwrap();
        let picture = image::load_from_memory(&made.bytes).unwrap();
        let pixels = picture.width() as f32 * picture.height() as f32;
        // A row or column more comes from rounding.
        assert!(pixels < MAX_PIXELS * 1.01, "{pixels}");
        let size = super::frame(&drawing).unwrap().size;
        let is_large = size.width * size.height * RENDERER_SCALE * RENDERER_SCALE > MAX_PIXELS;
        assert!(is_large && made.notice.is_some(), "{} x {}", size.width, size.height);
    }
}
