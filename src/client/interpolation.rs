use std::mem;

use bevy::{
    animation::animatable::Animatable,
    app::{App, Update},
    ecs::{
        component::{Component, Mutable},
        entity::Entity,
        query::{Changed, With, Without},
        reflect::ReflectComponent,
        schedule::{IntoScheduleConfigs as _, SystemSet},
        system::{ParallelCommands, Query, Res},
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
        C: Default + Clone + Component<Mutability = Mutable> + Animatable,
        T: Default + Send + Sync + 'static;
}

impl InterpolateApp for App {
    fn interpolate_component<C, T>(&mut self) -> &mut Self
    where
        C: Default + Clone + Component<Mutability = Mutable> + Animatable,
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

#[derive(Clone, Component, Reflect)]
#[reflect(Component)]
pub struct NoInterpolation;

fn no_interpolate<C>(
    commands: ParallelCommands,
    mut components: Query<(Entity, &Next<C>, &mut C), With<NoInterpolation>>,
) where
    C: Default + Clone + Component<Mutability = Mutable> + Animatable,
{
    components.par_iter_mut().for_each(|(e, next, mut cur)| {
        commands.command_scope(move |mut commands| {
            commands.entity(e).remove::<(Prev<C>, OldNext<C>)>();
        });
        *cur = next.component.clone();
    });
}

type InterpolateData<C> = (&'static Prev<C>, &'static Next<C>, &'static mut C);
type InterpolateFilter<C> = (With<Prev<C>>, Without<NoInterpolation>);

fn interpolate<C, T>(
    mut components: Query<InterpolateData<C>, InterpolateFilter<C>>,
    time: Res<Time<T>>,
) where
    C: Default + Clone + Component<Mutability = Mutable> + Animatable,
    T: Default + Send + Sync + 'static,
{
    let time = time.elapsed_secs_f64();
    components.par_iter_mut().for_each(|(prev, next, mut cur)| {
        let range = next.elapsed_secs - prev.0.elapsed_secs;
        let factor = ((time - prev.0.elapsed_secs) / range).clamp(0., 1.);

        *cur = C::interpolate(&prev.0.component, &next.component, factor as f32);
    });
}

type NextToPrevData<C> = (Entity, Option<&'static mut OldNext<C>>, &'static mut Next<C>);
type NextToPrevFilter<C> = (Changed<Next<C>>, Without<NoInterpolation>);

fn next_to_prev<C>(
    mut components: Query<NextToPrevData<C>, NextToPrevFilter<C>>,
    commands: ParallelCommands,
) where
    C: Default + Clone + Component<Mutability = Mutable> + Animatable,
{
    components.par_iter_mut().for_each(|(ent, mut old_next, next)| {
        commands.command_scope(|mut commands| {
            if let Some(OldNext(old_next)) = old_next.as_deref_mut() {
                let old_next = mem::replace(old_next, next.clone());
                commands.entity(ent).insert(Prev(old_next));
            } else {
                commands.entity(ent).insert(OldNext(next.clone()));
            }
        });
    });
}
