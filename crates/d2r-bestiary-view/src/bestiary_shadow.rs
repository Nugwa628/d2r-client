//! The preview's key-light slice. Reuses the scene's original skinned and rigid caster programs.
use d2r_render::map_actor::{ActorSet, ModelInstances, actor_source_bank};
use d2r_render::map_actor_shadow::{CasterPrograms, CasterShared, PlayerCaster, material_double_sided, secondary_shadow};
use d2r_render::map_shadows as sh;
use d2r_render::precise_stage::PreciseOwner;
use d2r_render::weaponcast::item_shadow_masks;
use std::collections::BTreeMap;
use std::path::Path;

pub type CasterInputs<'a> = (&'a PreciseOwner, &'a sh::CasterPipeline, sh::DepthPolicy);

pub fn actor_casts(entity: &[u8]) -> bool {
    item_shadow_masks(entity).is_ok_and(|masks| !masks.is_empty() && masks.values().all(|&m| sh::casts_into_slice(0, m)))
}

pub type ItemRules = BTreeMap<(String, String, u32), bool>;

pub fn item_rules(unit: &[u8], paths: &[String], read: &dyn Fn(&str) -> Result<Vec<u8>, String>) -> Result<ItemRules, String> {
    let masks = item_shadow_masks(unit)?;
    let mut rules = ItemRules::new();
    for path in paths.iter().filter(|&p| masks.get(p).is_some_and(|&m| sh::casts_into_slice(0, m))) {
        let bytes = read(path)?;
        let mut reader = d2r_assets::gr2::Reader::new(&bytes).map_err(|e| e.to_string())?;
        let model = d2r_assets::model::read_model(&mut reader).map_err(|e| e.to_string())?;
        for (index, mesh) in model.meshes.iter().enumerate() {
            for g in &mesh.groups {
                let double_sided = material_double_sided(&bytes, &mesh.name, Some(index), g.material).map_err(|e| e.to_string())?;
                rules.insert((path.clone(), mesh.name.clone(), g.first_index), double_sided);
            }
        }
    }
    Ok(rules)
}

pub struct KeyCaster {
    pub depth: wgpu::TextureView,
    pub actor: Option<PlayerCaster>,
    /// One rigid object root per cast item; grows with the drawn item count (weapon, Block shield,
    /// part attachments).
    items: Vec<(wgpu::Buffer, wgpu::BindGroup)>,
}

fn rigid_item(device: &wgpu::Device, pipe: &sh::CasterPipeline) -> (wgpu::Buffer, wgpu::BindGroup) {
    let root = device.create_buffer(&wgpu::BufferDescriptor { label: Some("Bestiary rigid shadow root"), size: 1536, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Bestiary rigid shadow object"),
        layout: &pipe.layouts[0],
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: root.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &pipe.view_cb, offset: 0, size: wgpu::BufferSize::new(1536) }) },
        ],
    });
    (root, group)
}

impl KeyCaster {
    pub fn new(casting: CasterInputs<'_>, root: &Path, set: &ActorSet, programs: Option<&CasterPrograms>, views: &[(String, wgpu::TextureView)], depth: Option<&wgpu::TextureView>) -> Result<Self, String> {
        Self::new_shared(casting, root, set, programs, None, views, depth)
    }

    pub fn new_shared((owner, pipe, policy): CasterInputs<'_>, root: &Path, set: &ActorSet, programs: Option<&CasterPrograms>, shared: Option<&CasterShared>, views: &[(String, wgpu::TextureView)], depth: Option<&wgpu::TextureView>) -> Result<Self, String> {
        let actor = programs.map(|p| match shared {
            Some(shared) => PlayerCaster::bind_shared(owner, root, p, shared, &set.casters, &[], views, secondary_shadow::enabled()),
            None => PlayerCaster::bind(owner, root, p, &set.casters, &[], views, policy),
        }.map_err(|e| e.to_string())).transpose()?;
        let device = owner.device();
        let depth = depth.cloned().unwrap_or_else(|| make_depth(device, sh::DIRECTIONAL_RESOLUTION).create_view(&Default::default()));
        let items = (0..2).map(|_| rigid_item(device, pipe)).collect();
        Ok(Self { depth, actor, items })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_on<'a>(&mut self, casting: CasterInputs<'_>, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, clip: &sh::M4, skin: &[[f32; 16]], bank: &[u8], items: impl Iterator<Item = (&'a ModelInstances, &'a ItemRules, sh::M4)>, depth: Option<&wgpu::TextureView>, append: bool) -> Result<(usize, usize), String> {
        self.draw_layers(casting, queue, enc, clip, skin, bank, items, depth, append, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_layers<'a>(&mut self, (owner, pipe, policy): CasterInputs<'_>, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, clip: &sh::M4, skin: &[[f32; 16]], bank: &[u8], items: impl Iterator<Item = (&'a ModelInstances, &'a ItemRules, sh::M4)>, depth: Option<&wgpu::TextureView>, append: bool, layers: Option<u32>) -> Result<(usize, usize), String> {
        if let Some(a) = self.actor.as_mut() {
            a.stage(queue, bank, skin).map_err(|e| e.to_string())?;
        }
        let items: Vec<_> = items.collect();
        while self.items.len() < items.len() {
            self.items.push(rigid_item(owner.device(), pipe));
        }
        let casters: Vec<_> = self.items.iter().zip(items).collect();
        if !casters.is_empty() {
            pipe.write_view(queue, 0, clip);
        }
        for ((root, _), (_, _, world)) in &casters {
            let item_bank = actor_source_bank(bank, world).map_err(|e| e.to_string())?;
            queue.write_buffer(root, 0, &item_bank[..1536]);
        }
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Bestiary key-light casters"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: depth.unwrap_or(&self.depth), depth_ops: Some(wgpu::Operations { load: if append { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(policy.clear) }, store: wgpu::StoreOp::Store }), stencil_ops: None }),
            ..Default::default()
        });
        let body = self.actor.as_mut().map_or(0, |a| a.record_layers(queue, &mut pass, clip, &pipe.pipeline, layers));
        let mut items = 0;
        for ((_, group), (models, rules, world)) in casters {
            let mirrored = d2r_render::map_standard::mirror_selector(&world);
            let pipelines = [&pipe.pipeline, &pipe.pipeline_cull_none, &pipe.pipeline_mirrored];
            for (path, mesh, vb, ib, first, count) in models.caster_draws() {
                let Some(&two) = rules.get(&(path.to_string(), mesh.to_string(), first)) else { continue };
                let cull = if two { sh::CasterCull::None } else { sh::CasterCull::Back };
                pass.set_pipeline(pipelines[sh::caster_pipeline_index(cull, mirrored)]);
                pass.set_bind_group(0, group, &[]);
                pass.set_vertex_buffer(0, vb.slice(..));
                pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(first..first + count, 0, 0..1);
                items += 1;
            }
        }
        Ok((body, items))
    }
}

pub fn make_depth(device: &wgpu::Device, size: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Bestiary key shadow depth"), size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: sh::SHADOW_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING, texture_binding_view_dimension: None, view_formats: &[],
    })
}
