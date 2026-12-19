//! Desktop presentation only. One store per open workspace, independent of graph refreshes.
use std::{
    collections::HashMap,
    fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Result, ensure};
use gpui::{Context, RenderImage};
use image::{
    DynamicImage, Frame, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage,
    imageops::FilterType,
};
use u_forge_core::ObjectId;

const SIDE: u32 = 128;
const INPUT_LIMIT: u64 = 16 << 20;
pub(crate) type Images = HashMap<ObjectId, Arc<RenderImage>>;

#[derive(Default)]
pub(crate) struct Avatars {
    directory: PathBuf,
    pub(crate) images: Images,
    pub(crate) busy: bool,
    pub(crate) error: Option<(ObjectId, &'static str)>,
}

impl Avatars {
    pub(crate) fn open(world: &Path, cx: &mut Context<Self>) -> Self {
        let directory = world.join("workspace-avatars");
        let root = directory.clone();
        cx.spawn(async move |this, cx| {
            let images = cx
                .background_executor()
                .spawn(async move { load(&root) })
                .await;
            this.update(cx, |store, cx| {
                store.images = images;
                store.busy = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
        Self {
            directory,
            busy: true,
            ..Default::default()
        }
    }

    pub(crate) fn change(&mut self, id: ObjectId, source: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let directory = self.directory.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { change(&directory, id, source.as_deref()) })
                .await;
            this.update(cx, |store, cx| {
                store.busy = false;
                match result {
                    Ok(next) => {
                        if let Some(old) = store.images.remove(&id) {
                            cx.drop_image(old, None);
                        }
                        if let Some(next) = next {
                            store.images.insert(id, next);
                        }
                    }
                    Err(message) => store.error = Some((id, message)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

fn decode(path: &Path, thumbnail: bool) -> Result<RgbaImage> {
    let max = if thumbnail { 128 << 10 } else { INPUT_LIMIT };
    let file = fs::File::open(path)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file() && metadata.len() <= max);
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= max);
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    ensure!(matches!(
        reader.format(),
        Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif)
    ));
    let side = if thumbnail { SIDE } else { 4096 };
    let mut limits = Limits::default();
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits);
    // The static decoder reads just the first GIF frame. Never collect animation frames.
    let mut decoder = reader.into_decoder()?;
    ensure!(decoder.total_bytes() <= 64 << 20);
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    if thumbnail {
        ensure!(image.width() == SIDE && image.height() == SIDE);
        return Ok(image.into_rgba8());
    }
    image.apply_orientation(orientation);
    let edge = image.width().min(image.height());
    let square = image.crop_imm(
        (image.width() - edge) / 2,
        (image.height() - edge) / 2,
        edge,
        edge,
    );
    Ok(square
        .resize_exact(SIDE, SIDE, FilterType::Triangle)
        .into_rgba8())
}

fn render(mut pixels: RgbaImage) -> Arc<RenderImage> {
    // GPUI's atlas expects BGRA; the local PNG stays RGBA.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new([Frame::new(pixels)]))
}

fn load(directory: &Path) -> Images {
    let Ok(entries) = fs::read_dir(directory) else {
        return Images::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = ObjectId::parse_str(name.to_str()?.strip_suffix(".png")?).ok()?;
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            Some((id, render(decode(&entry.path(), true).ok()?)))
        })
        .collect()
}

fn change(
    directory: &Path,
    id: ObjectId,
    source: Option<&Path>,
) -> Result<Option<Arc<RenderImage>>, &'static str> {
    let destination = directory.join(format!("{id}.png"));
    let Some(source) = source else {
        match fs::remove_file(destination) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err("Cannot reset avatar. Check workspace permissions."),
        }
        return Ok(None);
    };
    let pixels = decode(source, false).map_err(
        |_| "Choose a readable PNG, JPEG or GIF up to 16 MiB, 4096 × 4096 and 64 MiB decoded.",
    )?;
    save(directory, &destination, &pixels)
        .map_err(|_| "Cannot save avatar. Check workspace permissions and free space.")?;
    Ok(Some(render(pixels)))
}

fn save(directory: &Path, destination: &Path, pixels: &RgbaImage) -> Result<()> {
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    pixels.write_to(file.as_file_mut(), ImageFormat::Png)?;
    file.persist(destination)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{RgbImage, Rgba, codecs::gif::GifEncoder};

    #[test]
    fn avatar_reopens_without_source_and_invalid_replacement_preserves_pixels() -> Result<()> {
        let root = tempfile::tempdir()?;
        let world = root.path().join("world");
        let id = ObjectId::new_v4();
        let source = root.path().join("portrait.png");
        RgbaImage::from_pixel(23, 15, Rgba([30, 40, 50, 255])).save(&source)?;
        change(&world, id, Some(&source)).unwrap();
        fs::remove_file(&source)?;
        assert_eq!(
            &load(&world)[&id].as_bytes(0).unwrap()[..4],
            &[50, 40, 30, 255]
        );
        assert!(load(&root.path().join("other")).is_empty());

        fs::write(&source, b"not a png")?;
        assert!(change(&world, id, Some(&source)).is_err());
        RgbImage::new(4097, 1).save(&source)?;
        assert!(change(&world, id, Some(&source)).is_err());
        fs::File::create(&source)?.set_len(INPUT_LIMIT + 1)?;
        assert!(change(&world, id, Some(&source)).is_err());
        assert_eq!(load(&world).len(), 1);
        change(&world, id, None).unwrap();
        assert!(load(&world).is_empty());
        fs::write(world.join(format!("{id}.png")), b"broken")?;
        assert!(load(&world).is_empty());
        Ok(())
    }

    #[test]
    fn avatar_jpeg_and_static_first_gif_frame() -> Result<()> {
        let root = tempfile::tempdir()?;
        let jpeg = root.path().join("example.jpg");
        RgbImage::new(12, 6).save(&jpeg)?;
        assert_eq!(decode(&jpeg, false)?.dimensions(), (SIDE, SIDE));
        let gif = root.path().join("example.gif");
        GifEncoder::new(fs::File::create(&gif)?).encode_frames(
            [10, 20].map(|red| Frame::new(RgbaImage::from_pixel(4, 4, Rgba([red, 0, 0, 255])))),
        )?;
        let image = render(decode(&gif, false)?);
        assert_eq!(image.frame_count(), 1);
        assert_eq!(image.as_bytes(0).unwrap()[2], 10);
        Ok(())
    }
}
