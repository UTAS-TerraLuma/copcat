//! Draws raster layers in the 3D view: their tiles on the GPU, which of them
//! each view draws, and the pass that draws them (`raster.wgsl`).
//!
//! An image is a flat textured sheet, mipmapped and filtered when its texels
//! are smaller than a pixel and drawn crisp (nearest) when they're bigger.
//! Heights are coloured by height on the points' colour ramp, as a surface
//! at them (one vertex per texel, cells with a missing corner left out) or
//! flat.
//!
//! The pass runs after the points and eye-dome lighting, into the points'
//! colour with a depth buffer of its own, reading the points' depth to drop
//! fragments behind a point. So the points' depth, which eye-dome lighting,
//! the grid, survey markers and difference colouring use, never has a raster
//! in it: rasters aren't outlined or darkened by eye-dome lighting, don't
//! count as points, and never hide markers. Each raster is pushed back a
//! pixel or two's worth, so points lying on it are drawn over it, and
//! earlier layers a little further than later ones, so layers at one height
//! show the last in the list.
//!
//! Which tiles to draw is [`crate::raster_tiles`]'s choice; until one has
//! loaded, its ground is drawn from the coarser tiles that have
//! ([`raster_tiles::cover`]). Tiles stay on the GPU until there are more
//! than [`GPU_BUDGET_BYTES`] of them, when the least recently used go.

use std::collections::{HashMap, HashSet};

use eframe::egui_wgpu::wgpu;
use glam::Vec3;

use crate::camera::{OrbitCamera, Projection};
use crate::cloud::LayerId;
use crate::lod;
use crate::raster::{Level, PixelWindow, RasterInfo};
use crate::raster_stream::{RasterKind, TileData, TilePixels};
use crate::raster_tiles::{
    self, CachedTile, Placement, TileKey, TileSelection, TileView, choose_evictions, select_tiles,
};
use crate::subcloud::Footprint;

/// The most bytes of raster tiles kept on the GPU, for every raster
/// together. More are kept while one frame needs them.
pub const GPU_BUDGET_BYTES: u64 = 256 * 1024 * 1024;

/// How many screen pixels a texel may cover before finer tiles are wanted:
/// images and flat heights are drawn texel for pixel; surfaces at half that,
/// as each texel is a vertex.
fn texel_px(kind: RasterKind, surface: bool) -> f32 {
    match (kind, surface) {
        (RasterKind::Heights, true) => 2.0,
        _ => 1.0,
    }
}

/// How far a raster is pushed back from the camera, in pixels: enough that
/// points on it win, and half a pixel more for each layer drawn after it.
fn push_px(index: usize, count: usize) -> f32 {
    1.5 + 0.5 * count.saturating_sub(index + 1) as f32
}

/// How far below the lowest point of the clouds shown a flat raster is
/// drawn by default, in metres, so the points on the ground are over it.
const BELOW_CLOUD: f32 = 0.1;

/// Where flat rasters go by default, relative to the frame at `origin`:
/// just below the lowest point of the clouds shown (`cloud_min_z`, in the
/// frame), or at 0 in the files' coordinates without any.
pub fn default_sheet_z(cloud_min_z: Option<f32>, origin: [f64; 3]) -> f32 {
    cloud_min_z.map_or(-origin[2] as f32, |z| z - BELOW_CLOUD)
}

/// Where a raster layer is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sheet {
    /// Flat, at this height relative to the frame's origin.
    Flat(f32),
    /// At its heights (only for [`RasterKind::Heights`]).
    Surface,
}

/// A raster layer to draw this frame.
#[derive(Clone, Copy, Debug)]
pub struct RasterLayerDraw<'a> {
    pub id: LayerId,
    pub info: &'a RasterInfo,
    pub kind: RasterKind,
    /// The frame's origin, which the view's coordinates are relative to.
    pub origin: [f64; 3],
    pub sheet: Sheet,
    pub opacity: f32,
}

/// What [`RasterRenderer::prepare`] found missing for a view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RasterWants {
    /// Each layer's tiles to load, most wanted first, of those not on the
    /// GPU.
    pub missing: Vec<(LayerId, Vec<TileKey>)>,
}

/// Must match `Globals` in `raster.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Globals {
    view_proj: [[f32; 4]; 4],
    eye: [f32; 4],
    forward: [f32; 4],
    ramp: [f32; 4],
    clip_planes: [[f32; 4]; 4],
    clip_circle: [f32; 4],
}

/// Must match `Tile` in `raster.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct TileUniforms {
    corner: [f32; 2],
    axis_col: [f32; 2],
    axis_row: [f32; 2],
    tex_size: [f32; 2],
    rect_min: [f32; 2],
    rect_max: [f32; 2],
    z: f32,
    opacity: f32,
    push_px: f32,
    origin_z: f32,
    edge_min: [f32; 2],
    edge_max: [f32; 2],
}

/// Which pipeline a draw uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Image,
    Flat,
    Surface,
}

/// One draw: part of one tile's texture.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Draw {
    layer: LayerId,
    texture: TileKey,
    mode: Mode,
    uniforms: TileUniforms,
    vertices: u32,
}

/// A tile's texture on the GPU.
struct GpuTile {
    /// Its texture with whatever it's read through.
    bind_group: wgpu::BindGroup,
    /// The pixels of its level the texture holds.
    window: PixelWindow,
    bytes: u64,
    last_used: u64,
}

/// What a view draws its rasters with: see [`RasterRenderer`].
pub struct RasterViewport {
    globals: wgpu::Buffer,
    globals_bind_group: wgpu::BindGroup,
    /// Every draw's [`TileUniforms`], at a stride, grown when needed.
    tiles: wgpu::Buffer,
    tiles_bind_group: wgpu::BindGroup,
    capacity: usize,
    draws: Vec<Draw>,
    /// The rasters' own depth, at the view's size.
    depth: Option<([u32; 2], wgpu::TextureView)>,
}

impl RasterViewport {
    /// Whether the next draw draws any raster.
    pub fn has_draws(&self) -> bool {
        !self.draws.is_empty()
    }
}

/// Raster tiles on the GPU, and the pipelines that draw them.
pub struct RasterRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    globals_layout: wgpu::BindGroupLayout,
    tile_layout: wgpu::BindGroupLayout,
    image_layout: wgpu::BindGroupLayout,
    heights_layout: wgpu::BindGroupLayout,
    image_pipeline: wgpu::RenderPipeline,
    flat_pipeline: wgpu::RenderPipeline,
    surface_pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    /// Bytes from one draw's uniforms to the next.
    stride: u64,
    tiles: HashMap<(LayerId, TileKey), GpuTile>,
    resident_bytes: u64,
    /// The lowest and highest height in each layer's loaded tiles.
    heights: HashMap<LayerId, (f32, f32)>,
    /// Counts `prepare` calls, to find the least recently used tiles.
    frame: u64,
}

impl RasterRenderer {
    /// `points_depth_layout` is how the pass reads the points' depth: a
    /// bind group of it is passed to [`Self::pass`].
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        points_depth_layout: &wgpu::BindGroupLayout,
        color_format: wgpu::TextureFormat,
        depth_format: wgpu::TextureFormat,
    ) -> Self {
        let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("raster_globals_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: both,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let tile_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("raster_tile_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: both,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(size_of::<TileUniforms>() as u64),
                },
                count: None,
            }],
        });
        let texture_entry = |binding, filterable| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: both,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let image_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("raster_image_layout"),
            entries: &[
                texture_entry(0, true),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        // 32-bit floats can't be filtered everywhere: heights are read
        // texel by texel.
        let heights_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("raster_heights_layout"),
            entries: &[texture_entry(2, false)],
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("raster.wgsl"));
        let pipeline = |label, texture_layout, vertex, fragment| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[
                    Some(&globals_layout),
                    Some(points_depth_layout),
                    Some(&tile_layout),
                    Some(texture_layout),
                ],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vertex),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: depth_format,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: color_format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let image_pipeline = pipeline("raster_image", &image_layout, "vs_quad", "fs_image");
        let flat_pipeline = pipeline("raster_flat", &heights_layout, "vs_quad", "fs_flat");
        let surface_pipeline = pipeline(
            "raster_surface",
            &heights_layout,
            "vs_surface",
            "fs_surface",
        );
        // Crisp when a texel covers several pixels; mipmapped and smooth
        // when it covers less than one, so a far view doesn't shimmer.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("raster_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let stride = (size_of::<TileUniforms>() as u64).next_multiple_of(u64::from(
            device.limits().min_uniform_buffer_offset_alignment,
        ));
        Self {
            device: device.clone(),
            queue: queue.clone(),
            globals_layout,
            tile_layout,
            image_layout,
            heights_layout,
            image_pipeline,
            flat_pipeline,
            surface_pipeline,
            sampler,
            stride,
            tiles: HashMap::new(),
            resident_bytes: 0,
            heights: HashMap::new(),
            frame: 0,
        }
    }

    pub fn create_viewport(&self) -> RasterViewport {
        let globals = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("raster_globals"),
            size: size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("raster_globals"),
            layout: &self.globals_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals.as_entire_binding(),
            }],
        });
        let (tiles, tiles_bind_group) = self.create_tile_uniforms(16);
        RasterViewport {
            globals,
            globals_bind_group,
            tiles,
            tiles_bind_group,
            capacity: 16,
            draws: Vec::new(),
            depth: None,
        }
    }

    fn create_tile_uniforms(&self, capacity: usize) -> (wgpu::Buffer, wgpu::BindGroup) {
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("raster_tiles"),
            size: self.stride * capacity as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("raster_tiles"),
            layout: &self.tile_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: wgpu::BufferSize::new(size_of::<TileUniforms>() as u64),
                }),
            }],
        });
        (buffer, bind_group)
    }

    /// Whether tile `key` of `layer` is on the GPU.
    pub fn has_tile(&self, layer: LayerId, key: TileKey) -> bool {
        self.tiles.contains_key(&(layer, key))
    }

    /// The lowest and highest height in `layer`'s loaded tiles, if it's
    /// heights and any have loaded.
    pub fn height_range(&self, layer: LayerId) -> Option<(f32, f32)> {
        self.heights.get(&layer).copied()
    }

    /// Uploads tile `key` of `layer`, replacing any copy of it.
    pub fn insert_tile(&mut self, layer: LayerId, key: TileKey, tile: &TileData) {
        let size = wgpu::Extent3d {
            width: tile.window.width.max(1),
            height: tile.window.height.max(1),
            depth_or_array_layers: 1,
        };
        let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        let write = |texture: &wgpu::Texture, mip: u32, bytes: &[u8], texel_bytes: u32| {
            let width = (size.width >> mip).max(1);
            let height = (size.height >> mip).max(1);
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: mip,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(width * texel_bytes),
                    rows_per_image: None,
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
        };
        let bind_group = match &tile.pixels {
            TilePixels::Image { mips } => {
                let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("raster_image_tile"),
                    size,
                    mip_level_count: mips.len().max(1) as u32,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage,
                    view_formats: &[],
                });
                for (mip, bytes) in mips.iter().enumerate() {
                    write(&texture, mip as u32, bytes, 4);
                }
                let view = texture.create_view(&Default::default());
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("raster_image_tile"),
                    layout: &self.image_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                    ],
                })
            }
            TilePixels::Heights { values, range } => {
                let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("raster_height_tile"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R32Float,
                    usage,
                    view_formats: &[],
                });
                write(&texture, 0, bytemuck::cast_slice(values), 4);
                if let Some((low, high)) = *range {
                    let entry = self.heights.entry(layer).or_insert((low, high));
                    *entry = (entry.0.min(low), entry.1.max(high));
                }
                let view = texture.create_view(&Default::default());
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("raster_height_tile"),
                    layout: &self.heights_layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&view),
                    }],
                })
            }
        };
        let bytes = tile.gpu_bytes();
        let gpu = GpuTile {
            bind_group,
            window: tile.window,
            bytes,
            last_used: self.frame,
        };
        self.resident_bytes += bytes;
        if let Some(previous) = self.tiles.insert((layer, key), gpu) {
            self.resident_bytes -= previous.bytes;
        }
    }

    /// Drops every tile of `layer`, for closing it.
    pub fn clear_layer(&mut self, layer: LayerId) {
        let resident = &mut self.resident_bytes;
        self.tiles.retain(|(id, _), tile| {
            let keep = *id != layer;
            if !keep {
                *resident -= tile.bytes;
            }
            keep
        });
        self.heights.remove(&layer);
    }

    /// Chooses the tiles to draw `layers` with in `viewport`, seen by
    /// `camera` at `size` pixels and clipped to `clip`, from those on the
    /// GPU, for its next draw; frees the least recently used tiles if over
    /// budget. Returns the tiles to load.
    pub fn prepare(
        &mut self,
        viewport: &mut RasterViewport,
        layers: &[RasterLayerDraw<'_>],
        camera: &OrbitCamera,
        size: [u32; 2],
        clip: Option<Footprint>,
    ) -> RasterWants {
        self.frame += 1;
        let view = TileView::new(camera, size).clipped_to(clip);
        let mut draws = Vec::new();
        let mut wants = RasterWants::default();
        for (index, layer) in layers.iter().enumerate() {
            let levels = &layer.info.levels;
            let surface = layer.sheet == Sheet::Surface && layer.kind == RasterKind::Heights;
            let z = match layer.sheet {
                Sheet::Flat(z) => (z, z),
                Sheet::Surface => self
                    .heights
                    .get(&layer.id)
                    .map_or((0.0, 0.0), |&(low, high)| {
                        let base = layer.origin[2] as f32;
                        (low - base, high - base)
                    }),
            };
            let placement = Placement {
                levels,
                origin: layer.origin,
                z,
            };
            let selection = select_tiles(&placement, &view, texel_px(layer.kind, surface));
            let missing = self.mark_used(layer.id, &selection);
            wants.missing.push((layer.id, missing));
            let push = push_px(index, layers.len());
            for &key in &selection.draw {
                self.draw_tile(&mut draws, layer, surface, push, key);
            }
        }
        // Tiles used in this frame or the last stay (two views may draw in
        // one frame).
        let keep_since = self.frame.saturating_sub(1);
        let cached = self
            .tiles
            .iter()
            .map(|(&id, tile)| CachedTile {
                id,
                last_used: tile.last_used,
                bytes: tile.bytes,
            })
            .collect();
        for id in choose_evictions(cached, self.resident_bytes, GPU_BUDGET_BYTES, keep_since) {
            if let Some(tile) = self.tiles.remove(&id) {
                self.resident_bytes -= tile.bytes;
            }
        }
        self.upload_draws(viewport, draws);
        wants
    }

    /// Marks the tiles `selection` loads that are on the GPU as used now;
    /// returns those that aren't, in order.
    fn mark_used(&mut self, layer: LayerId, selection: &TileSelection) -> Vec<TileKey> {
        let mut missing = Vec::new();
        let mut seen = HashSet::new();
        for &key in &selection.load {
            if !seen.insert(key) {
                continue;
            }
            match self.tiles.get_mut(&(layer, key)) {
                Some(tile) => tile.last_used = self.frame,
                None => missing.push(key),
            }
        }
        missing
    }

    /// Adds the draws for tile `key` of `layer`: from its own texture, or
    /// while it hasn't loaded, from the coarser loaded tiles covering it.
    fn draw_tile(
        &mut self,
        draws: &mut Vec<Draw>,
        layer: &RasterLayerDraw<'_>,
        surface: bool,
        push: f32,
        key: TileKey,
    ) {
        let levels = &layer.info.levels;
        let textures = if self.has_tile(layer.id, key) {
            vec![key]
        } else {
            match raster_tiles::cover(levels, key, |tile| self.has_tile(layer.id, tile)) {
                Some(tiles) => tiles,
                None => return,
            }
        };
        let Some(own) = levels[key.level].tile_window(key.tx, key.ty) else {
            return;
        };
        for texture in textures {
            let Some(gpu) = self.tiles.get_mut(&(layer.id, texture)) else {
                continue;
            };
            gpu.last_used = self.frame;
            let window = gpu.window;
            let level = &levels[texture.level];
            // The tile's own pixels, in the texture's level.
            let rect = scale_window(own, &levels[key.level], level);
            if let Some(draw) = tile_draw(layer, level, texture, window, rect, surface, push) {
                draws.push(draw);
            }
        }
    }

    fn upload_draws(&self, viewport: &mut RasterViewport, draws: Vec<Draw>) {
        if draws.len() > viewport.capacity {
            let capacity = draws.len().next_power_of_two();
            (viewport.tiles, viewport.tiles_bind_group) = self.create_tile_uniforms(capacity);
            viewport.capacity = capacity;
        }
        if !draws.is_empty() {
            let mut bytes = vec![0u8; self.stride as usize * draws.len()];
            for (i, draw) in draws.iter().enumerate() {
                let start = i * self.stride as usize;
                bytes[start..start + size_of::<TileUniforms>()]
                    .copy_from_slice(bytemuck::bytes_of(&draw.uniforms));
            }
            self.queue.write_buffer(&viewport.tiles, 0, &bytes);
        }
        viewport.draws = draws;
    }

    /// Draws `viewport`'s rasters into `color`, at `size`, seen by `camera`,
    /// hidden behind the points whose depth `points_depth` reads; heights
    /// coloured over `z_range`, as the points are. Does nothing if there
    /// are none.
    #[expect(clippy::too_many_arguments, reason = "one pass's every input")]
    pub fn pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        viewport: &mut RasterViewport,
        color: &wgpu::TextureView,
        points_depth: &wgpu::BindGroup,
        size: [u32; 2],
        camera: &OrbitCamera,
        z_range: [f32; 2],
        clip: ([[f32; 4]; 4], [f32; 4]),
    ) {
        if viewport.draws.is_empty() {
            return;
        }
        if viewport.depth.as_ref().is_none_or(|(at, _)| *at != size) {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("raster_depth"),
                size: wgpu::Extent3d {
                    width: size[0],
                    height: size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            viewport.depth = Some((size, texture.create_view(&Default::default())));
        }
        self.queue.write_buffer(
            &viewport.globals,
            0,
            bytemuck::bytes_of(&globals(camera, size, z_range, clip)),
        );
        let Some((_, depth)) = &viewport.depth else {
            return;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("raster_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &viewport.globals_bind_group, &[]);
        pass.set_bind_group(1, points_depth, &[]);
        for (i, draw) in viewport.draws.iter().enumerate() {
            let Some(tile) = self.tiles.get(&(draw.layer, draw.texture)) else {
                continue;
            };
            pass.set_pipeline(match draw.mode {
                Mode::Image => &self.image_pipeline,
                Mode::Flat => &self.flat_pipeline,
                Mode::Surface => &self.surface_pipeline,
            });
            let offset = (i as u64 * self.stride) as u32;
            pass.set_bind_group(2, &viewport.tiles_bind_group, &[offset]);
            pass.set_bind_group(3, &tile.bind_group, &[]);
            pass.draw(0..draw.vertices, 0..1);
        }
    }
}

/// [`Globals`] for a view.
fn globals(
    camera: &OrbitCamera,
    size: [u32; 2],
    z_range: [f32; 2],
    (clip_planes, clip_circle): ([[f32; 4]; 4], [f32; 4]),
) -> Globals {
    let [width, height] = size.map(|side| side.max(1) as f32);
    let perspective = camera.projection() == Projection::Perspective;
    let metres_per_px = 1.0 / lod::pixel_scale(camera, size).max(1e-9);
    let forward: Vec3 = -camera.backward();
    Globals {
        view_proj: camera.view_projection(width / height).to_cols_array_2d(),
        eye: camera
            .eye()
            .extend(if perspective { 1.0 } else { 0.0 })
            .to_array(),
        forward: forward.extend(metres_per_px).to_array(),
        ramp: [z_range[0], z_range[1], 0.0, 0.0],
        clip_planes,
        clip_circle,
    }
}

/// `window` of level `from` in level `to`'s pixels, as `[min, max]`
/// corners: levels are scaled versions of each other.
fn scale_window(window: PixelWindow, from: &Level, to: &Level) -> [[f64; 2]; 2] {
    let sx = f64::from(to.width) / f64::from(from.width.max(1));
    let sy = f64::from(to.height) / f64::from(from.height.max(1));
    let (c, r) = (f64::from(window.col), f64::from(window.row));
    let (w, h) = (f64::from(window.width), f64::from(window.height));
    [[c * sx, r * sy], [(c + w) * sx, (r + h) * sy]]
}

/// The draw of `rect` (pixels of `level`) from tile `texture`, whose
/// texture holds `window`; `None` if nothing of it is left to draw.
fn tile_draw(
    layer: &RasterLayerDraw<'_>,
    level: &Level,
    texture: TileKey,
    window: PixelWindow,
    rect: [[f64; 2]; 2],
    surface: bool,
    push: f32,
) -> Option<Draw> {
    let t = &level.transform;
    let [x, y] = t.pixel_to_world(f64::from(window.col), f64::from(window.row));
    let corner = [(x - layer.origin[0]) as f32, (y - layer.origin[1]) as f32];
    let (col0, row0) = (f64::from(window.col), f64::from(window.row));
    let mut uniforms = TileUniforms {
        corner,
        axis_col: [t.pixel_width as f32, t.skew_y as f32],
        axis_row: [t.skew_x as f32, t.pixel_height as f32],
        tex_size: [window.width as f32, window.height as f32],
        opacity: layer.opacity,
        push_px: push,
        origin_z: layer.origin[2] as f32,
        z: match layer.sheet {
            Sheet::Flat(z) => z,
            Sheet::Surface => 0.0,
        },
        ..TileUniforms::default()
    };
    let (mode, vertices) = if surface {
        // Cells between texel centres, from the first texel whose centre is
        // in the rectangle (or the window's first) to the window's last
        // (which may be the next tile's first, read for this).
        let first = |min: f64, start: f64| ((min - start - 0.5).ceil().max(0.0)) as u32;
        let last = |max: f64, start: f64, size: u32| {
            (((max - start + 0.5).ceil()) as u32).min(size.saturating_sub(1))
        };
        let (c0, r0) = (first(rect[0][0], col0), first(rect[0][1], row0));
        let (c1, r1) = (
            last(rect[1][0], col0, window.width),
            last(rect[1][1], row0, window.height),
        );
        let (across, down) = (c1.saturating_sub(c0), r1.saturating_sub(r0));
        if across == 0 || down == 0 {
            return None;
        }
        uniforms.rect_min = [c0 as f32, r0 as f32];
        uniforms.rect_max = [across as f32, down as f32];
        // The level's first and last texels, from this texture's first.
        uniforms.edge_min = [-(col0 as f32), -(row0 as f32)];
        uniforms.edge_max = [
            level.width as f32 - 1.0 - col0 as f32,
            level.height as f32 - 1.0 - row0 as f32,
        ];
        (Mode::Surface, across * down * 6)
    } else {
        let clamp = |value: f64, start: f64, size: u32| (value - start).clamp(0.0, f64::from(size));
        let min = [
            clamp(rect[0][0], col0, window.width),
            clamp(rect[0][1], row0, window.height),
        ];
        let max = [
            clamp(rect[1][0], col0, window.width),
            clamp(rect[1][1], row0, window.height),
        ];
        if max[0] <= min[0] || max[1] <= min[1] {
            return None;
        }
        uniforms.rect_min = min.map(|v| v as f32);
        uniforms.rect_max = max.map(|v| v as f32);
        let mode = match layer.kind {
            RasterKind::Image => Mode::Image,
            RasterKind::Heights => Mode::Flat,
        };
        (mode, 6)
    };
    Some(Draw {
        layer: layer.id,
        texture,
        mode,
        uniforms,
        vertices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::{GeoTransform, WorldRect};

    fn info(levels: Vec<Level>) -> RasterInfo {
        RasterInfo {
            width: levels[0].width,
            height: levels[0].height,
            bands: 1,
            sample_type: crate::raster::SampleType::F32,
            tile_size: Some([levels[0].tile_width, levels[0].tile_height]),
            nodata: None,
            transform: levels[0].transform,
            epsg: None,
            crs: None,
            pixel_is_point: false,
            bounds: WorldRect::new([0.0, 0.0], [1.0, 1.0]),
            levels,
        }
    }

    fn level(width: u32, height: u32, tile: u32, resolution: f64) -> Level {
        Level {
            width,
            height,
            tile_width: tile,
            tile_height: tile,
            tiled: true,
            has_mask: false,
            transform: GeoTransform {
                origin_x: 1000.0,
                pixel_width: resolution,
                skew_x: 0.0,
                origin_y: 2000.0,
                skew_y: 0.0,
                pixel_height: -resolution,
            },
        }
    }

    fn layer<'a>(info: &'a RasterInfo, kind: RasterKind, sheet: Sheet) -> RasterLayerDraw<'a> {
        RasterLayerDraw {
            id: LayerId(1),
            info,
            kind,
            origin: [1000.0, 2000.0, 100.0],
            sheet,
            opacity: 1.0,
        }
    }

    #[test]
    fn a_surface_tile_should_span_its_own_and_the_borrowed_texel_centres() {
        let info = info(vec![level(100, 60, 32, 1.0)]);
        let layer = layer(&info, RasterKind::Heights, Sheet::Surface);
        let key = TileKey::new(0, 1, 0);
        let own = info.levels[0].tile_window(1, 0).unwrap();
        // 32 px from column 32, with column 64 and row 32 borrowed.
        let window = PixelWindow::new(32, 0, 33, 33);
        let rect = scale_window(own, &info.levels[0], &info.levels[0]);
        let draw = tile_draw(&layer, &info.levels[0], key, window, rect, true, 1.0).unwrap();
        assert_eq!(draw.mode, Mode::Surface);
        assert_eq!(draw.uniforms.rect_min, [0.0, 0.0]);
        assert_eq!(
            draw.uniforms.rect_max,
            [32.0, 32.0],
            "cells across and down"
        );
        assert_eq!(draw.vertices, 32 * 32 * 6);
        assert_eq!(draw.uniforms.corner, [32.0, 0.0]);
        assert_eq!(draw.uniforms.origin_z, 100.0);
    }

    #[test]
    fn a_tile_drawn_from_a_coarser_one_should_use_only_its_part() {
        // Level 1 is half the size: full-resolution tile (1, 0), columns
        // 32..64, is columns 16..32 of level 1's only tile.
        let levels = vec![level(100, 60, 32, 1.0), level(50, 30, 64, 2.0)];
        let info = info(levels);
        let layer = layer(&info, RasterKind::Image, Sheet::Flat(-1.0));
        let own = info.levels[0].tile_window(1, 0).unwrap();
        let rect = scale_window(own, &info.levels[0], &info.levels[1]);
        assert_eq!(rect, [[16.0, 0.0], [32.0, 16.0]]);
        let window = PixelWindow::new(0, 0, 50, 30);
        let draw = tile_draw(
            &layer,
            &info.levels[1],
            TileKey::new(1, 0, 0),
            window,
            rect,
            false,
            1.0,
        )
        .unwrap();
        assert_eq!(draw.mode, Mode::Image);
        assert_eq!(draw.uniforms.rect_min, [16.0, 0.0]);
        assert_eq!(draw.uniforms.rect_max, [32.0, 16.0]);
        assert_eq!(draw.uniforms.tex_size, [50.0, 30.0]);
        assert_eq!(draw.uniforms.axis_row, [0.0, -2.0]);
        assert_eq!(draw.uniforms.z, -1.0);
    }

    #[test]
    fn default_sheet_z_should_sit_just_below_the_clouds() {
        assert_eq!(default_sheet_z(Some(-12.0), [0.0, 0.0, 100.0]), -12.1);
        // At the files' 0 without a cloud.
        assert_eq!(default_sheet_z(None, [0.0, 0.0, 100.0]), -100.0);
    }

    #[test]
    fn earlier_layers_should_be_pushed_further_back() {
        assert!(push_px(0, 3) > push_px(1, 3));
        assert!(push_px(1, 3) > push_px(2, 3));
        assert_eq!(push_px(0, 1), push_px(2, 3));
    }
}
