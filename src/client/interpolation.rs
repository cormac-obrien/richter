use std::mem;

use bevy::{
    animation::animatable::Animatable,
    app::{App, Update},
    ecs::{
        change_detection::DetectChangesMut as _,
        component::{Component, Mutable},
        entity::Entity,
        query::{Changed, Or, With, Without},
        reflect::ReflectComponent,
        schedule::{IntoScheduleConfigs as _, SystemSet},
        system::{Commands, ParallelCommands, Query, Res},
    },
    reflect::Reflect,
    time::Time,
};

/// Interpolates components, in `Update`. Order whatever writes [`Next`] or sets the time before
/// this.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct InterpolationSystems;

pub trait InterpolateApp {
    fn interpolate_component<C, T>(&mut self) -> &mut Self
    where
        C: Default + Clone + PartialEq + Component<Mutability = Mutable> + Animatable,
        T: Default + Send + Sync + 'static;
}

impl InterpolateApp for App {
    fn interpolate_component<C, T>(&mut self) -> &mut Self
    where
        C: Default + Clone + PartialEq + Component<Mutability = Mutable> + Animatable,
        T: Default + Send + Sync + 'static,
    {
        self.add_systems(
            Update,
            (no_interpolate::<C>, next_to_prev::<C>, interpolate::<C, T>)
                .chain()
                .in_set(InterpolationSystems),
        )
    }
}

#[derive(Clone, Component, Reflect)]
#[reflect(Component)]
#[repr(transparent)]
struct Prev<C>(Next<C>)
where
    C: Default + Component;

#[derive(Clone, Component, Reflect)]
#[reflect(Component)]
#[repr(transparent)]
struct OldNext<C>(Next<C>)
where
    C: Default + Component;

#[derive(Clone, Component, Reflect)]
#[reflect(Component)]
#[require(C)]
pub struct Next<C>
where
    C: Default + Component,
{
    pub component: C,
    pub elapsed_secs: f64,
}

/// Sparse, as entities are often switched in and out of this.
#[derive(Clone, Component, Reflect)]
#[component(storage = "SparseSet")]
#[reflect(Component)]
pub struct NoInterpolation;

type Uninterpolated<C> = (With<NoInterpolation>, Or<(With<Prev<C>>, With<OldNext<C>>)>);

fn no_interpolate<C>(
    mut commands: Commands,
    mut components: Query<(&Next<C>, &mut C), With<NoInterpolation>>,
    // The entities which still have state from being interpolated.
    stale: Query<Entity, Uninterpolated<C>>,
) where
    C: Default + Clone + PartialEq + Component<Mutability = Mutable> + Animatable,
{
    for entity in &stale {
        commands.entity(entity).remove::<(Prev<C>, OldNext<C>)>();
    }

    components.par_iter_mut().for_each(|(next, mut cur)| {
        cur.set_if_neq(next.component.clone());
    });
}

type InterpolateData<C> = (&'static Prev<C>, &'static Next<C>, &'static mut C);
type InterpolateFilter<C> = (With<Prev<C>>, Without<NoInterpolation>);

fn interpolate<C, T>(
    mut components: Query<InterpolateData<C>, InterpolateFilter<C>>,
    time: Res<Time<T>>,
) where
    C: Default + Clone + PartialEq + Component<Mutability = Mutable> + Animatable,
    T: Default + Send + Sync + 'static,
{
    let time = time.elapsed_secs_f64();
    components.par_iter_mut().for_each(|(prev, next, mut cur)| {
        let range = next.elapsed_secs - prev.0.elapsed_secs;
        let factor = ((time - prev.0.elapsed_secs) / range).clamp(0., 1.);

        // Entities which aren't moving shouldn't count as changed.
        cur.set_if_neq(C::interpolate(&prev.0.component, &next.component, factor as f32));
    });
}

type NextToPrevData<C> =
    (Entity, Option<&'static mut Prev<C>>, Option<&'static mut OldNext<C>>, &'static Next<C>);
type NextToPrevFilter<C> = (Changed<Next<C>>, Without<NoInterpolation>);

fn next_to_prev<C>(
    mut components: Query<NextToPrevData<C>, NextToPrevFilter<C>>,
    commands: ParallelCommands,
) where
    C: Default + Clone + PartialEq + Component<Mutability = Mutable> + Animatable,
{
    components.par_iter_mut().for_each(|(entity, prev, old_next, next)| {
        let Some(mut old_next) = old_next else {
            commands.command_scope(|mut commands| {
                commands.entity(entity).insert(OldNext(next.clone()));
            });
            return;
        };

        let previous = mem::replace(&mut old_next.0, next.clone());
        match prev {
            Some(mut prev) => prev.0 = previous,
            None => commands.command_scope(|mut commands| {
                commands.entity(entity).insert(Prev(previous));
            }),
        }
    });
}
