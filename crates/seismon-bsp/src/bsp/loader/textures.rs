use bsp::*;
use loader::BspLoadCtx;
use wgpu_types::{Extent3d, TextureDimension, TextureFormat};

use crate::*;

pub struct EmbeddedTextures {
    pub images: HashMap<String, (Image, Handle<Image>)>,
    pub textures: HashMap<String, BspEmbeddedTexture>,
}

fn is_cutout_texture(name: &str) -> bool {
    name.as_bytes()[0] == b'{'
}

impl EmbeddedTextures {
    pub async fn setup<'a, 'lc>(ctx: &mut BspLoadCtx<'a, 'lc>) -> anyhow::Result<Self> {
        let config = &ctx.loader.tb_server.config;

        // Have to clone `texture_palette` for the borrow checker. Can't figure out why.
        // Can't and_then because of the await.
        let palette = match &config.texture_palette {
            Some(palette_path) => {
                match ctx.load_context.read_asset_bytes(palette_path.clone()).await.ok() {
                    Some(bytes) => Palette::parse(&bytes)
                        .map_err(|err| anyhow!("Parsing palette file {palette_path:?}: {err}"))?,
                    None => QUAKE_PALETTE.clone(),
                }
            }
            None => QUAKE_PALETTE.clone(),
        };

        let images: HashMap<String, (Image, Handle<Image>)> = ctx
            .data
            .textures
            .iter()
            .flatten()
            .filter(|texture| texture.data.full.is_some())
            .map(|texture| {
                let Some(data) = &texture.data.full else { unreachable!() };
                let name = texture.header.name;

                let is_cutout_texture = is_cutout_texture(name.as_str());

                let palette = texture.data.palette.as_ref().unwrap_or(&palette);

                let image = Image::new(
                    Extent3d {
                        width: texture.header.width,
                        height: texture.header.height,
                        ..default()
                    },
                    TextureDimension::D2,
                    data.iter()
                        .copied()
                        .flat_map(|pixel| {
                            if config.embedded_texture_cutouts && is_cutout_texture && pixel == 255
                            {
                                [0; 4]
                            } else {
                                let [r, g, b] = palette.colors[pixel as usize];
                                [r, g, b, 255]
                            }
                        })
                        .collect(),
                    TextureFormat::Rgba8UnormSrgb,
                    config.bsp_textures_asset_usages,
                );

                let image_handle =
                    ctx.load_context.get_label_handle(format!("{TEXTURE_PREFIX}{name}"));

                (name.as_str().to_string(), (image, image_handle))
            })
            .collect();

        let mut textures: HashMap<String, BspEmbeddedTexture> =
            HashMap::with_capacity_and_hasher(images.len(), default());

        for (name, (image, image_handle)) in &images {
            #[cfg(feature = "client")]
            let is_cutout_texture = is_cutout_texture(name);

            let material = (config.load_embedded_texture)(EmbeddedTextureLoadView {
                parent_view: TextureLoadView {
                    name: name.as_str(),
                    tb_server: &ctx.loader.tb_server,
                    load_context: ctx.load_context,
                    asset_server: ctx.asset_server,
                    entities: ctx.entities,
                    #[cfg(feature = "client")]
                    alpha_mode: is_cutout_texture.then_some(AlphaMode::Mask(0.5)),
                    embedded_textures: Some(&images),
                },

                bsp_format: ctx.data.parse_ctx.format,
                image_handle,
                image,
            })
            .await;

            textures
                .insert(name.clone(), BspEmbeddedTexture { image: image_handle.clone(), material });
        }

        Ok(Self { images, textures })
    }

    /// Loads the placeholder images, and returns the embedded textures.
    pub fn finalize(self, ctx: &mut BspLoadCtx) -> HashMap<String, BspEmbeddedTexture> {
        for (name, (image, _)) in self.images {
            ctx.load_context.add_labeled_asset(format!("{TEXTURE_PREFIX}{name}"), image);
        }

        self.textures
    }
}
