#!/usr/bin/env python3
"""Изолированная сборка GPUI 0.2.2 с экспериментальным Linux video atlas.

Не изменяет registry source, исходный Cargo.lock или установленный Desktop.
Патч применяется только к архиву с проверенным SHA-256; несовпадение любого
контекстного якоря останавливает сборку.
"""
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
APP = ROOT / "apps" / "velox-desktop"
STAGE = APP / "target" / "mutable-atlas-src"
VERSION = "0.2.2"
CHECKSUM = "979b45cfa6ec723b6f42330915a1b3769b930d02b2d505f9697f8ca602bee707"


def replace(path, old, new):
    """Применяет единственный ожидаемый фрагмент исходника."""
    source = path.read_text()
    if source.count(old) != 1:
        raise RuntimeError(f"GPUI patch anchor mismatch: {path}: {old[:80]!r}")
    path.write_text(source.replace(old, new))


def patch(root):
    """Расширяет API Atlas, Blade и Window; сохраняет исходную лицензию."""
    platform = root / "src/platform.rs"
    replace(platform, "    fn remove(&self, key: &AtlasKey);", """    fn get_or_update_video(
        &self,
        _key: &AtlasKey,
        _revision: crate::ImageId,
        _size: Size<DevicePixels>,
        _bytes: &[u8],
    ) -> Result<(AtlasTile, crate::VideoImageStatus)> {
        anyhow::bail!("Mutable video atlas unsupported by this backend")
    }
    fn remove(&self, key: &AtlasKey);""")
    window = root / "src/window.rs"
    replace(window, "/// Represents the two different phases when dispatching events.", """/// Result of a paint_video_image call. Uploads are queued, not GPU completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoImageStatus {
    /// A new atlas region was allocated.
    Allocated,
    /// Existing region will receive new pixels.
    Updated,
    /// Same revision; no upload queued.
    Reused,
}

/// Represents the two different phases when dispatching events.""")
    replace(window, "    /// Paint a surface into the scene for the next frame at the current z-index.", """    /// Paint one BGRA video tile with a stable atlas identity and immutable revision.
    /// The caller must reserve stable_id exclusively for this video tile and
    /// release it with drop_video_image when its geometry changes.
    pub fn paint_video_image(
        &mut self,
        bounds: Bounds<Pixels>,
        stable_id: crate::ImageId,
        data: Arc<RenderImage>,
    ) -> Result<VideoImageStatus> {
        self.invalidator.debug_assert_paint();
        let bytes = data.as_bytes(0).ok_or_else(|| anyhow!("Missing video pixels"))?;
        let params = RenderImageParams { image_id: stable_id, frame_index: 0 };
        let (tile, status) = self.sprite_atlas.get_or_update_video(
            &params.into(), data.id, data.size(0), bytes,
        )?;
        let scale_factor = self.scale_factor();
        let bounds = bounds.scale(scale_factor);
        let content_mask = self.content_mask().scale(scale_factor);
        let opacity = self.element_opacity();
        self.next_frame.scene.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            grayscale: false,
            bounds: bounds.map_origin(|origin| origin.floor()).map_size(|size| size.ceil()),
            content_mask,
            corner_radii: Corners::default(),
            tile,
            opacity,
        });
        Ok(status)
    }

    /// Retire an exclusive video atlas identity; does not drop CPU image data.
    pub fn drop_video_image(&mut self, stable_id: crate::ImageId) {
        let params = RenderImageParams { image_id: stable_id, frame_index: 0 };
        self.sprite_atlas.remove(&params.into());
    }

    /// Paint a surface into the scene for the next frame at the current z-index.""")
    atlas = root / "src/platform/blade/blade_atlas.rs"
    replace(atlas, "    uploads: Vec<PendingUpload>,", """    uploads: Vec<PendingUpload>,
    video_revisions: FxHashMap<AtlasKey, crate::ImageId>,
    video_work: bool,
    retired_textures: Vec<BladeAtlasTexture>,""")
    replace(atlas, "            uploads: Vec::new(),", """            uploads: Vec::new(),
            video_revisions: Default::default(),
            video_work: false,
            retired_textures: Vec::new(),""")
    replace(atlas, "        self.storage.destroy(&self.gpu);", """        self.release_retired();
        self.storage.destroy(&self.gpu);""")
    replace(atlas, "    pub fn before_frame(&self, gpu_encoder: &mut gpu::CommandEncoder) {", """    pub(crate) fn needs_video_sync(&self) -> bool {
        let lock = self.0.lock();
        lock.video_work || !lock.retired_textures.is_empty()
    }

    pub fn before_frame(&self, gpu_encoder: &mut gpu::CommandEncoder) {""")
    replace(atlas, "        lock.flush(gpu_encoder);", """        lock.release_retired();
        lock.flush(gpu_encoder);
        lock.video_work = false;""")
    replace(atlas, "    fn remove(&self, key: &AtlasKey) {", """    fn get_or_update_video(
        &self,
        key: &AtlasKey,
        revision: crate::ImageId,
        size: Size<DevicePixels>,
        bytes: &[u8],
    ) -> Result<(AtlasTile, crate::VideoImageStatus)> {
        use crate::VideoImageStatus;
        anyhow::ensure!(matches!(key, AtlasKey::Image(_)), "Not an image key");
        let w = size.width.0;
        let h = size.height.0;
        anyhow::ensure!(w > 0 && h > 0 && w <= 256 && h <= 256, "Invalid video tile dimensions");
        anyhow::ensure!(bytes.len() == w as usize * h as usize * 4, "Invalid BGRA size");
        let mut lock = self.0.lock();
        let (tile, status) = if let Some(tile) = lock.tiles_by_key.get(key).cloned() {
            anyhow::ensure!(tile.bounds.size == size, "Video tile geometry changed");
            anyhow::ensure!(lock.video_revisions.contains_key(key), "Video key collides with static image");
            if lock.video_revisions.get(key) == Some(&revision) {
                return Ok((tile, VideoImageStatus::Reused));
            }
            // Remove an unsubmitted write to the same region; last revision wins.
            lock.uploads.retain(|upload| upload.id != tile.texture_id || upload.bounds != tile.bounds);
            (tile, VideoImageStatus::Updated)
        } else {
            let tile = lock.allocate(size, key.texture_kind());
            lock.tiles_by_key.insert(key.clone(), tile.clone());
            (tile, VideoImageStatus::Allocated)
        };
        lock.upload_texture(tile.texture_id, tile.bounds, bytes);
        lock.video_revisions.insert(key.clone(), revision);
        lock.video_work = true;
        Ok((tile, status))
    }

    fn remove(&self, key: &AtlasKey) {""")
    replace(atlas, """        let Some(id) = lock.tiles_by_key.remove(key).map(|tile| tile.texture_id) else {
            return;
        };""", """        lock.video_revisions.remove(key);
        let Some(tile) = lock.tiles_by_key.remove(key) else {
            return;
        };
        let id = tile.texture_id;
        lock.uploads.retain(|upload| upload.id != id || upload.bounds != tile.bounds);""")
    replace(atlas, "                texture.destroy(&lock.gpu);", """                lock.initializations.retain(|pending| *pending != id);
                // Old frame may still sample this allocation. Destruction is
                // deferred until the renderer has waited for its sync point.
                lock.retired_textures.push(texture);""")
    replace(atlas, "impl BladeAtlasState {\n    fn allocate", """impl BladeAtlasState {
    fn release_retired(&mut self) {
        for mut texture in self.retired_textures.drain(..) {
            texture.destroy(&self.gpu);
        }
    }

    fn allocate""")
    renderer = root / "src/platform/blade/blade_renderer.rs"
    replace(renderer, """    pub fn draw(&mut self, scene: &Scene) {
        self.command_encoder.start();""", """    pub fn draw(&mut self, scene: &Scene) {
        // Conservative trial: wait before rewriting an atlas region or
        // destroying a retired texture. Blade handles transfer/render order.
        if self.atlas.needs_video_sync() {
            self.wait_for_gpu();
        }
        self.command_encoder.start();""")

    patch_surface(root)


def patch_surface(root):
    """Добавляет отдельную BGRA texture и один sprite для всего framebuffer."""
    platform = root / "src/platform.rs"
    replace(platform, "    fn remove(&self, key: &AtlasKey);", """    fn get_or_update_surface(
        &self,
        _key: &AtlasKey,
        _size: Size<DevicePixels>,
        _regions: &[crate::VideoRegion],
    ) -> Result<(AtlasTile, crate::VideoSurfaceStatus)> {
        anyhow::bail!("Video surface unsupported by this backend")
    }
    fn remove(&self, key: &AtlasKey);""")
    window = root / "src/window.rs"
    replace(window, "/// Represents the two different phases when dispatching events.", """/// One immutable BGRA tile in a complete row-major video surface snapshot.
pub struct VideoRegion {
    /// Origin in guest pixels.
    pub origin: [u16; 2],
    /// Latest immutable tile revision.
    pub image: Arc<RenderImage>,
}

/// Counts queued surface operations, not GPU completion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoSurfaceStatus {
    /// New dedicated texture allocations (zero or one).
    pub allocated: u64,
    /// Regions with newly queued pixel uploads.
    pub updated: u64,
    /// Regions whose revision was already queued or uploaded.
    pub reused: u64,
}

/// Validate a complete, nonoverlapping 256-pixel grid before touching the GPU.
pub fn validate_video_regions(dimensions: [u16; 2], regions: &[VideoRegion]) -> Result<()> {
    let [w, h] = dimensions.map(usize::from);
    anyhow::ensure!(w > 0 && h > 0 && w <= 4096 && h <= 4096
        && w * h <= 2560 * 1600, "Invalid video surface dimensions");
    let cols = w.div_ceil(256);
    anyhow::ensure!(regions.len() == cols * h.div_ceil(256), "Incomplete video grid");
    for (index, region) in regions.iter().enumerate() {
        let x = index % cols * 256;
        let y = index / cols * 256;
        let tw = (w - x).min(256);
        let th = (h - y).min(256);
        anyhow::ensure!(region.origin == [x as u16, y as u16], "Invalid tile origin");
        let bytes = region.image.as_bytes(0).ok_or_else(|| anyhow!("Missing tile pixels"))?;
        let size = region.image.size(0);
        anyhow::ensure!(size.width.0 == tw as i32 && size.height.0 == th as i32
            && bytes.len() == tw * th * 4, "Invalid video region dimensions");
    }
    Ok(())
}

/// Represents the two different phases when dispatching events.""")
    replace(window, "    /// Retire an exclusive video atlas identity; does not drop CPU image data.", """    /// Paint one dedicated BGRA texture, uploading only changed grid regions.
    /// Stable identity must be exclusive and replaced when dimensions change.
    pub fn paint_video_surface(
        &mut self,
        bounds: Bounds<Pixels>,
        stable_id: crate::ImageId,
        dimensions: [u16; 2],
        regions: &[VideoRegion],
    ) -> Result<VideoSurfaceStatus> {
        self.invalidator.debug_assert_paint();
        validate_video_regions(dimensions, regions)?;
        let [w, h] = dimensions;
        let size = size(DevicePixels(i32::from(w)), DevicePixels(i32::from(h)));
        let params = RenderImageParams { image_id: stable_id, frame_index: 0 };
        let (tile, status) = self.sprite_atlas.get_or_update_surface(
            &params.into(), size, regions,
        )?;
        let scale_factor = self.scale_factor();
        let bounds = bounds.scale(scale_factor);
        let content_mask = self.content_mask().scale(scale_factor);
        let opacity = self.element_opacity();
        self.next_frame.scene.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            grayscale: false,
            bounds: bounds.map_origin(|origin| origin.floor()).map_size(|size| size.ceil()),
            content_mask,
            corner_radii: Corners::default(),
            tile,
            opacity,
        });
        Ok(status)
    }

    /// Retire an exclusive video atlas identity; does not drop CPU image data.""")
    atlas = root / "src/platform/blade/blade_atlas.rs"
    replace(atlas, "    video_revisions: FxHashMap<AtlasKey, crate::ImageId>,", """    video_revisions: FxHashMap<AtlasKey, crate::ImageId>,
    surface_revisions: FxHashMap<AtlasKey, Vec<crate::ImageId>>,""")
    replace(atlas, "            video_revisions: Default::default(),", """            video_revisions: Default::default(),
            surface_revisions: Default::default(),""")
    replace(atlas, "    fn remove(&self, key: &AtlasKey) {", """    fn get_or_update_surface(
        &self,
        key: &AtlasKey,
        size: Size<DevicePixels>,
        regions: &[crate::VideoRegion],
    ) -> Result<(AtlasTile, crate::VideoSurfaceStatus)> {
        // Window::paint_video_surface already validated the complete grid.
        let mut lock = self.0.lock();
        let mut status = crate::VideoSurfaceStatus::default();
        let tile = if let Some(tile) = lock.tiles_by_key.get(key).cloned() {
            anyhow::ensure!(tile.bounds.size == size, "Video surface geometry changed");
            anyhow::ensure!(lock.surface_revisions.contains_key(key), "Video key collision");
            tile
        } else {
            // Dedicated texture is never shared with text, icons or other tiles.
            let texture = lock.push_texture(size, AtlasTextureKind::Polychrome, true);
            texture.live_atlas_keys = 1;
            let tile = AtlasTile {
                texture_id: texture.id,
                tile_id: crate::TileId(0),
                padding: 0,
                bounds: Bounds {
                    origin: Point { x: DevicePixels(0), y: DevicePixels(0) },
                    size,
                },
            };
            lock.tiles_by_key.insert(key.clone(), tile.clone());
            status.allocated = 1;
            tile
        };
        let old = lock.surface_revisions.remove(key).unwrap_or_default();
        let mut revisions = Vec::with_capacity(regions.len());
        for (index, region) in regions.iter().enumerate() {
            let revision = region.image.id;
            revisions.push(revision);
            if old.get(index) == Some(&revision) {
                status.reused += 1;
                continue;
            }
            let bounds = Bounds {
                origin: Point {
                    x: DevicePixels(i32::from(region.origin[0])),
                    y: DevicePixels(i32::from(region.origin[1])),
                },
                size: region.image.size(0),
            };
            let bytes = region.image.as_bytes(0).ok_or_else(|| anyhow::anyhow!("Missing video pixels"))?;
            lock.uploads.retain(|upload| upload.id != tile.texture_id || upload.bounds != bounds);
            lock.upload_texture(tile.texture_id, bounds, bytes);
            status.updated += 1;
        }
        lock.surface_revisions.insert(key.clone(), revisions);
        lock.video_work |= status.updated > 0;
        Ok((tile, status))
    }

    fn remove(&self, key: &AtlasKey) {""")
    replace(atlas, "        lock.video_revisions.remove(key);", """        lock.video_revisions.remove(key);
        let dedicated = lock.surface_revisions.remove(key).is_some();""")
    replace(atlas, "        lock.uploads.retain(|upload| upload.id != id || upload.bounds != tile.bounds);", """        lock.uploads.retain(|upload| upload.id != id || (!dedicated && upload.bounds != tile.bounds));""")
    replace(atlas, "                .find_map(|texture| texture.allocate(size))", """                .filter(|texture| !texture.dedicated)
                .find_map(|texture| texture.allocate(size))""")
    replace(atlas, "        let texture = self.push_texture(size, texture_kind);", "        let texture = self.push_texture(size, texture_kind, false);")
    replace(atlas, """        kind: AtlasTextureKind,
    ) -> &mut BladeAtlasTexture {""", """        kind: AtlasTextureKind,
        dedicated: bool,
    ) -> &mut BladeAtlasTexture {""")
    replace(atlas, "        let size = min_size.max(&DEFAULT_ATLAS_SIZE);", """        let size = if dedicated { min_size } else { min_size.max(&DEFAULT_ATLAS_SIZE) };""")
    replace(atlas, '            name: "atlas",', '            name: if dedicated { "velox video surface" } else { "atlas" },')
    replace(atlas, "            allocator: etagere::BucketedAtlasAllocator::new(size.into()),", """            // Dedicated texture never uses this allocator.
            allocator: etagere::BucketedAtlasAllocator::new(
                if dedicated { DEFAULT_ATLAS_SIZE.into() } else { size.into() }),
            dedicated,""")
    replace(atlas, "    allocator: BucketedAtlasAllocator,", "    allocator: BucketedAtlasAllocator,\n    dedicated: bool,")


def write_if_changed(path, content):
    """Не инвалидирует Cargo без изменения содержимого."""
    if not path.exists() or path.read_text() != content:
        path.write_text(content)


def prepare():
    """Проверяет Cargo archive, готовит отдельные manifest/lock и patch."""
    host = subprocess.check_output(["rustc", "-vV"], text=True).split("host: ")[1].splitlines()[0]
    subprocess.run(["cargo", "fetch", "--locked", "--manifest-path", str(APP / "Cargo.toml"),
                    "--target", host], check=True)
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).expanduser()
    candidates = sorted((cargo_home / "registry/cache").glob(f"*/gpui-{VERSION}.crate"))
    archive = next((p for p in candidates if hashlib.sha256(p.read_bytes()).hexdigest() == CHECKSUM), None)
    if archive is None:
        raise RuntimeError("Verified GPUI crate archive not found")
    STAGE.mkdir(parents=True, exist_ok=True)
    stamp = hashlib.sha256(Path(__file__).read_bytes()).hexdigest() + CHECKSUM
    vendor = STAGE / f"gpui-{VERSION}"
    marker = vendor / ".velox-patch"
    if not marker.exists() or marker.read_text() != stamp:
        with tempfile.TemporaryDirectory(dir=STAGE) as temp:
            with tarfile.open(archive, "r:gz") as tar:
                tar.extractall(temp, filter="data")
            extracted = Path(temp) / vendor.name
            patch(extracted)
            (extracted / ".velox-patch").write_text(stamp)
            if vendor.exists():
                shutil.rmtree(vendor)
            extracted.rename(vendor)
    manifest = (APP / "Cargo.toml").read_text()
    if manifest.count("[patch.crates-io]") != 1:
        raise RuntimeError("Unexpected patch section")
    manifest = manifest.replace("[patch.crates-io]", f'[patch.crates-io]\ngpui = {{ path = "{vendor.name}" }}')
    write_if_changed(STAGE / "Cargo.toml", manifest)
    lock = (APP / "Cargo.lock").read_text()
    old = (f'name = "gpui"\nversion = "{VERSION}"\n'
           'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
           f'checksum = "{CHECKSUM}"\n')
    if lock.count(old) != 1:
        raise RuntimeError("Original Cargo.lock does not match pinned GPUI")
    write_if_changed(STAGE / "Cargo.lock", lock.replace(old, f'name = "gpui"\nversion = "{VERSION}"\n'))
    for name in ("src", "build.rs"):
        dest = STAGE / name
        source = APP / name
        if not dest.is_symlink():
            dest.symlink_to(source, target_is_directory=source.is_dir())
        elif dest.resolve() != source.resolve():
            raise RuntimeError(f"Unexpected symlink: {dest}")
    return STAGE / "Cargo.toml"


def main():
    """Запускает check/test/run с отдельным lock, без изменения registry."""
    args = sys.argv[1:]
    if not args or args[0] not in ("check", "test", "run", "build"):
        raise SystemExit("usage: gpui-mutable-atlas.py check|test|run|build [cargo options]")
    manifest = prepare()
    env = dict(os.environ, VELOX_BUILD_MUTABLE_ATLAS="1")
    env.setdefault("CARGO_TARGET_DIR", str(APP / "target"))
    subprocess.run(["cargo", args[0], "--manifest-path", str(manifest), "--locked", *args[1:]],
                   env=env, check=True)


if __name__ == "__main__":
    main()
