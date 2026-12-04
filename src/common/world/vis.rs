//! Potentially visible sets (PVS), from the visibility data of a map's BSP.
//!
//! The server uses these to decide which entities a client might be able to see, like Quake's
//! `SV_FatPVS` and `SV_WriteEntitiesToClient`.

use std::{ops::ControlFlow, sync::Arc};

use bevy::{ecs::resource::Resource, math::Vec3};
use bitvec::{field::BitField, slice::BitSlice, vec::BitVec};
use qbsp::{
    BspData,
    data::nodes::{BspNodeRef, BspPlane},
};

/// How far (in each axis) around the viewer's eye position leaves are included in its
/// [fat PVS](Vis::add_fat_pvs), so that the viewer can't see into a leaf it is right on the edge
/// of without the leaf's contents being sent. Same as Quake's `SV_FatPVS`.
const FAT_PVS_RADIUS: f32 = 8.;

/// The world BSP's tree and visibility data.
///
/// Leaf sets are bit sets indexed by leaf number (leaf 0, the shared solid/out-of-bounds leaf, is
/// never set by a real PVS, but is still indexed so that leaf numbers don't need adjusting).
#[derive(Resource, Clone)]
pub struct Vis {
    data: Arc<BspData>,
    /// The number of leaves covered by the visibility data, not counting leaf 0.
    visleafs: usize,
    /// Whether the map was compiled without visibility data, in which case everything is visible.
    no_vis: bool,
}

impl Vis {
    pub fn new(data: Arc<BspData>) -> Self {
        let visleafs = data
            .models
            .first()
            .and_then(|world| world.visleafs.0)
            .map_or(data.leaves.len().saturating_sub(1), |visleafs| visleafs as usize);
        let no_vis = data.visibility.visdata.is_empty();

        Self { data, visleafs, no_vis }
    }

    /// The number of bits a leaf set needs.
    pub fn num_leaves(&self) -> usize {
        self.visleafs + 1
    }

    fn world_root(&self) -> Option<BspNodeRef> {
        Some(self.data.models.first()?.hulls.root)
    }

    /// The leaf of the world containing `point`.
    pub fn leaf_at_point(&self, point: Vec3) -> usize {
        match self.world_root() {
            Some(root) => self.data.leaf_at_point_in_node(root, point),
            None => 0,
        }
    }

    /// Calls `f` with each (non-solid) leaf of the world which `[mins, maxs]` touches, until `f`
    /// returns [`ControlFlow::Break`].
    ///
    /// This is the tree walk shared by Quake's `SV_FindTouchedLeafs` and `SV_AddToFatPVS`.
    pub fn leaves_in_box(
        &self,
        mins: Vec3,
        maxs: Vec3,
        mut f: impl FnMut(usize) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let Some(root) = self.world_root() else {
            return ControlFlow::Continue(());
        };

        self.leaves_in_box_from(root, mins, maxs, &mut f)
    }

    fn leaves_in_box_from(
        &self,
        mut node_ref: BspNodeRef,
        mins: Vec3,
        maxs: Vec3,
        f: &mut impl FnMut(usize) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        loop {
            match node_ref {
                BspNodeRef::Leaf(leaf) => {
                    // Leaf 0 is the solid leaf that every solid part of the map shares; Quake skips
                    // solid leaves here.
                    return match leaf as usize {
                        0 => ControlFlow::Continue(()),
                        leaf => f(leaf),
                    };
                }
                BspNodeRef::Node(node) => {
                    let Some(node) = self.data.nodes.get(node as usize) else {
                        return ControlFlow::Continue(());
                    };
                    let Some(plane) = self.data.planes.get(node.plane_idx as usize) else {
                        return ControlFlow::Continue(());
                    };

                    match box_on_plane_side(mins, maxs, plane) {
                        PlaneSide::Front => node_ref = *node.front,
                        PlaneSide::Back => node_ref = *node.back,
                        PlaneSide::Both => {
                            self.leaves_in_box_from(*node.front, mins, maxs, f)?;
                            node_ref = *node.back;
                        }
                    }
                }
            }
        }
    }

    /// Adds every leaf in `leaf`'s potentially visible or audible set to `out`, or every leaf if
    /// `leaf` has no visibility data (like Quake's `Mod_LeafPVS` returning `mod_novis`).
    fn add_leaf_set(&self, set: LeafSet, leaf: usize, out: &mut BitVec) {
        let num_leaves = self.num_leaves();
        if out.len() < num_leaves {
            out.resize(num_leaves, false);
        }

        let leaves = if self.no_vis || leaf == 0 {
            None
        } else {
            match set {
                LeafSet::Visible => self.data.potentially_visible_set(leaf),
                LeafSet::Audible => self.data.potentially_audible_set(leaf),
            }
            .and_then(|leaves| leaves.into_leaf_indices().ok())
        };

        match leaves {
            Some(leaves) => {
                // `qbsp` decodes up to the total number of leaves rather than `visleafs`, which
                // reads past the end of this leaf's data, so stop at the last vis leaf.
                for leaf in leaves.take_while(|&leaf| leaf <= self.visleafs) {
                    out.set(leaf, true);
                }
            }
            None => out[..num_leaves].fill(true),
        }
    }

    fn add_leaf_pvs(&self, leaf: usize, out: &mut BitVec) {
        self.add_leaf_set(LeafSet::Visible, leaf, out);
    }

    /// Replaces `out` with the PVS of the leaf containing `point`, like Quake's
    /// `Mod_LeafPVS(Mod_PointInLeaf(point))`.
    pub fn leaf_pvs(&self, point: Vec3, out: &mut BitVec) {
        out.clear();
        self.add_leaf_pvs(self.leaf_at_point(point), out);
    }

    /// Replaces `out` with the potentially audible set stored in the BSP for the leaf containing
    /// `point`.
    ///
    /// Only Quake 2 maps store this separately; for every other format it's the same as the PVS.
    /// It is *not* QuakeWorld's PHS (see [`Self::hearable`]).
    pub fn leaf_audible(&self, point: Vec3, out: &mut BitVec) {
        out.clear();
        self.add_leaf_set(LeafSet::Audible, self.leaf_at_point(point), out);
    }

    /// Replaces `out` with the "fat" PVS around `org`: the union of the PVS of every leaf near
    /// `org`. Equivalent to Quake's `SV_FatPVS`.
    pub fn fat_pvs(&self, org: Vec3, out: &mut BitVec) {
        self.fat_set(LeafSet::Visible, org, out);
    }

    /// Like [`Self::fat_pvs`], but with the BSP's potentially audible sets (see
    /// [`Self::leaf_audible`]).
    pub fn fat_audible(&self, org: Vec3, out: &mut BitVec) {
        self.fat_set(LeafSet::Audible, org, out);
    }

    fn fat_set(&self, set: LeafSet, org: Vec3, out: &mut BitVec) {
        out.clear();
        out.resize(self.num_leaves(), false);

        let radius = Vec3::splat(FAT_PVS_RADIUS);
        let _ = self.leaves_in_box(org - radius, org + radius, |leaf| {
            self.add_leaf_set(set, leaf, out);
            ControlFlow::Continue(())
        });
    }

    /// Whether any leaf touched by `[mins, maxs]` is in `pvs`.
    ///
    /// Unlike Quake, there is no limit to how many leaves an entity can touch (Quake only
    /// records the first 16, so it can wrongly cull large entities).
    pub fn box_visible(&self, mins: Vec3, maxs: Vec3, pvs: &BitVec) -> bool {
        self.leaves_in_box(mins, maxs, |leaf| {
            if pvs.get(leaf).is_some_and(|bit| *bit) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_break()
    }

    /// Whether a sound whose source leaf has the potentially audible set `source` (see
    /// [`Self::leaf_audible`]) can be heard by a listener whose set is `listener`, i.e. whether
    /// the listener is in the source's potentially hearable set (PHS).
    ///
    /// QuakeWorld's `SV_CalcPHS` precomputes `PHS(source) = ⋃ PVS(m) for m ∈ PVS(source)` and
    /// checks the listener's leaf against it. If the sets are symmetric (which they nearly always
    /// are), that's the same as the two sets sharing a leaf. Checking that directly avoids
    /// building the table, which takes O(leaves²) memory and time.
    ///
    /// The sets come from the BSP's audible data rather than its visible data, which differ for
    /// Quake 2 maps. Whether this check is right for those hasn't been verified yet.
    pub fn hearable(source: &BitSlice, listener: &BitSlice) -> bool {
        let len = source.len().min(listener.len());
        source[..len]
            .chunks(usize::BITS as usize)
            .zip(listener[..len].chunks(usize::BITS as usize))
            .any(|(a, b)| a.load_le::<usize>() & b.load_le::<usize>() != 0)
    }

    /// Whether `point` is in `pvs`.
    pub fn point_visible(&self, point: Vec3, pvs: &BitVec) -> bool {
        // Leaf 0 is never visible (Quake: `l < 0`).
        match self.leaf_at_point(point) {
            0 => false,
            leaf => pvs.get(leaf).is_some_and(|bit| *bit),
        }
    }
}

/// Which of a leaf's sets to read from the BSP.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum LeafSet {
    Visible,
    Audible,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum PlaneSide {
    Front,
    Back,
    Both,
}

/// Which side(s) of `plane` the box `[mins, maxs]` is on, like Quake's `BoxOnPlaneSide`.
fn box_on_plane_side(mins: Vec3, maxs: Vec3, plane: &BspPlane) -> PlaneSide {
    // The corners of the box nearest to and furthest along the plane's normal.
    let near = Vec3::select(plane.normal.cmpge(Vec3::ZERO), mins, maxs);
    let far = Vec3::select(plane.normal.cmpge(Vec3::ZERO), maxs, mins);

    let front = plane.normal.dot(far) >= plane.dist;
    let back = plane.normal.dot(near) < plane.dist;

    match (front, back) {
        (true, false) => PlaneSide::Front,
        (false, true) => PlaneSide::Back,
        // A degenerate box can't be on neither side, but treat it as both to be safe.
        _ => PlaneSide::Both,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(path: &str) -> Vis {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("Reading {path:?}: {e}"));
        let data = BspData::parse(qbsp::BspParseInput {
            bsp: &bytes,
            lit: None,
            settings: Default::default(),
        })
        .expect("Parsing BSP");

        Vis::new(Arc::new(data))
    }

    fn lq_e0m1() -> Vis {
        load("crates/seismon-bsp/assets/maps/librequake/lq_e0m1.bsp")
    }

    fn leaf_centre(vis: &Vis, leaf: usize) -> Vec3 {
        let bound = &vis.data.leaves[leaf].bound;
        (bound.min + bound.max) / 2.
    }

    fn pvs_of(vis: &Vis, leaf: usize) -> BitVec {
        let mut out = BitVec::new();
        vis.add_leaf_pvs(leaf, &mut out);
        out
    }

    #[test]
    fn map_has_vis() {
        let vis = lq_e0m1();
        assert!(!vis.no_vis);
        assert!(vis.visleafs > 1);
        assert!(vis.visleafs < vis.data.leaves.len());
    }

    #[test]
    fn every_leaf_sees_itself() {
        let vis = lq_e0m1();
        for leaf in 1..=vis.visleafs {
            let pvs = pvs_of(&vis, leaf);
            assert!(pvs[leaf], "Leaf {leaf} can't see itself");
            assert!(!pvs[0], "Leaf {leaf} can see the solid leaf");
            assert_eq!(pvs.len(), vis.num_leaves());
        }
    }

    #[test]
    fn some_leaves_are_hidden() {
        let vis = lq_e0m1();
        let hidden = (1..=vis.visleafs).any(|leaf| pvs_of(&vis, leaf)[1..].not_all());
        assert!(hidden, "Every leaf can see every other leaf, so vis isn't being decoded");
    }

    /// Vis compilers don't guarantee that visibility is symmetric, but it nearly always is, so
    /// lots of asymmetry would mean the data is being decoded wrongly.
    #[test]
    fn pvs_is_nearly_symmetric() {
        let vis = lq_e0m1();
        let all = (0..=vis.visleafs).map(|leaf| pvs_of(&vis, leaf)).collect::<Vec<_>>();
        let mut visible = 0;
        let mut asymmetric = 0;
        for a in 1..=vis.visleafs {
            for b in 1..=vis.visleafs {
                visible += usize::from(all[a][b]);
                asymmetric += usize::from(all[a][b] && !all[b][a]);
            }
        }
        eprintln!("{asymmetric} of {visible} visible pairs are asymmetric");
        assert!(
            asymmetric * 100 < visible,
            "{asymmetric} of {visible} visible pairs are asymmetric"
        );
    }

    #[test]
    fn solid_leaf_sees_everything() {
        let vis = lq_e0m1();
        assert!(pvs_of(&vis, 0).all());
    }

    #[test]
    fn fat_pvs_contains_leaf_pvs() {
        let vis = lq_e0m1();
        let mut fat = BitVec::new();
        let mut thin = BitVec::new();
        for leaf in 1..=vis.visleafs {
            let centre = leaf_centre(&vis, leaf);
            if vis.leaf_at_point(centre) != leaf {
                // Leaves aren't necessarily convex around their bounding box's centre.
                continue;
            }

            vis.leaf_pvs(centre, &mut thin);
            vis.fat_pvs(centre, &mut fat);
            assert!(thin[leaf]);
            for visible in thin.iter_ones() {
                assert!(fat[visible], "Leaf {leaf}'s fat PVS is missing {visible}");
            }
        }
    }

    #[test]
    fn box_contains_point_leaf() {
        let vis = lq_e0m1();
        for leaf in 1..=vis.visleafs {
            let centre = leaf_centre(&vis, leaf);
            let point_leaf = vis.leaf_at_point(centre);
            if point_leaf == 0 {
                continue;
            }

            let mut found = false;
            let _ = vis.leaves_in_box(centre - 1., centre + 1., |touched| {
                found |= touched == point_leaf;
                ControlFlow::Continue(())
            });
            assert!(found, "Box around {centre} doesn't touch its leaf {point_leaf}");

            let mut pvs = BitVec::repeat(false, vis.num_leaves());
            pvs.set(point_leaf, true);
            assert!(vis.box_visible(centre - 1., centre + 1., &pvs));
            assert!(vis.point_visible(centre, &pvs));
        }
    }

    /// `hearable` must agree with QuakeWorld's precomputed PHS wherever the PVS is symmetric.
    #[test]
    fn hearable_matches_quakeworld_phs() {
        let vis = lq_e0m1();
        let all = (0..=vis.visleafs).map(|leaf| pvs_of(&vis, leaf)).collect::<Vec<_>>();
        let symmetric = |a: usize, b: usize| all[a][b] == all[b][a];
        let mut mismatches = 0;
        let mut checked = 0;
        for source in 1..=vis.visleafs {
            // `SV_CalcPHS`
            let mut phs = BitVec::repeat(false, vis.num_leaves());
            for visible in all[source].iter_ones() {
                phs |= &all[visible];
            }

            assert!(phs[source], "Leaf {source} can't hear itself");
            for visible in all[source].iter_ones() {
                assert!(phs[visible], "Leaf {source}'s PHS is missing visible leaf {visible}");
            }

            for listener in 1..=vis.visleafs {
                let fully_symmetric = all[source].iter_ones().all(|m| symmetric(m, listener));
                if !fully_symmetric {
                    continue;
                }
                checked += 1;
                mismatches +=
                    usize::from(phs[listener] != Vis::hearable(&all[source], &all[listener]));
            }
        }
        assert!(checked > 0);
        assert_eq!(mismatches, 0, "{mismatches} of {checked} pairs disagree with the PHS");
    }

    /// Only Quake 2 maps store audible sets separately, so for this map they must match the PVS.
    #[test]
    fn audible_matches_visible_for_quake_1() {
        let vis = lq_e0m1();
        for leaf in 0..=vis.visleafs {
            let mut audible = BitVec::new();
            vis.add_leaf_set(LeafSet::Audible, leaf, &mut audible);
            assert_eq!(audible, pvs_of(&vis, leaf), "Leaf {leaf}'s audible set isn't its PVS");
        }

        let mut fat = BitVec::new();
        let mut fat_audible = BitVec::new();
        for leaf in 1..=vis.visleafs {
            let centre = leaf_centre(&vis, leaf);
            vis.fat_pvs(centre, &mut fat);
            vis.fat_audible(centre, &mut fat_audible);
            assert_eq!(fat, fat_audible);
        }
    }

    #[test]
    fn hearable_handles_partial_words() {
        // Lengths that aren't a multiple of the word size, with the only shared bit in the tail.
        let mut a = BitVec::repeat(false, 70);
        let mut b = BitVec::repeat(false, 70);
        a.set(69, true);
        assert!(!Vis::hearable(&a, &b));
        b.set(69, true);
        assert!(Vis::hearable(&a, &b));
        assert!(!Vis::hearable(&a[..69], &b[..69]));
    }

    #[test]
    fn solid_leaf_is_hearable_everywhere() {
        let vis = lq_e0m1();
        let solid = pvs_of(&vis, 0);
        for leaf in 1..=vis.visleafs {
            assert!(Vis::hearable(&solid, &pvs_of(&vis, leaf)));
        }
    }

    #[test]
    fn plane_sides() {
        let plane =
            BspPlane { normal: Vec3::X, dist: 10., ty: qbsp::data::nodes::BspPlaneType::AxialX };
        assert_eq!(box_on_plane_side(Vec3::splat(11.), Vec3::splat(12.), &plane), PlaneSide::Front);
        assert_eq!(box_on_plane_side(Vec3::splat(8.), Vec3::splat(9.), &plane), PlaneSide::Back);
        assert_eq!(box_on_plane_side(Vec3::splat(9.), Vec3::splat(11.), &plane), PlaneSide::Both);
    }
}
