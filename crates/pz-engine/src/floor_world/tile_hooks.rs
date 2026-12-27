//! Runtime services used by Lua's IsoGridSquare tile placement and removal.
use super::*;
use pz_world::process_items::ProcessItemQueues;
use pz_world::process_objects::ProcessObjects;
use pz_world::square_mutation::{
    try_flag_object_for_hot_save, ObjectRef, SquareMutationHooks, WorldCall,
};
use pz_world::{GameRand, IsoObjectRef};

pub(super) struct TileHooks {
    pub objects: Rc<RefCell<ProcessObjects>>,
    pub items: ProcessItemQueues,
}

impl SquareMutationHooks for TileHooks {
    fn world_call(
        &mut self,
        _: ObjectRef,
        obj: IsoObjectRef,
        _: &mut dyn GameRand,
        call: WorldCall,
    ) {
        // addToWorld records these registrations before the subclass Lua
        // continuation. A removal can run reentrantly from that continuation.
        match call {
            WorldCall::ProcessIsoObjectAdd => self.objects.borrow_mut().add(&obj),
            WorldCall::StaticUpdater { add } => self.objects.borrow_mut().static_updater(&obj, add),
            _ => {}
        }
    }

    fn rotten_food_removal_days(&self) -> i32 {
        rotten_food_removal_days()
    }

    fn try_world_call(
        &mut self,
        _: ObjectRef,
        obj: IsoObjectRef,
        _: &mut dyn GameRand,
        call: WorldCall,
    ) -> HostResult<()> {
        match call {
            WorldCall::ProcessIsoObjectRemove => self.objects.borrow_mut().queue_remove(&obj),
            WorldCall::StaticUpdater { add } => self.objects.borrow_mut().static_updater(&obj, add),
            WorldCall::FlagForHotSave => return try_flag_object_for_hot_save(&obj),
            WorldCall::ProcessItems {
                container,
                add: false,
            } => {
                let body = obj
                    .try_borrow()
                    .map_err(|_| RuntimeHostError::Borrowed("tile inventories"))?;
                if let Some(runtime) = &body.runtime_containers {
                    let c = runtime
                        .iter()
                        .nth(container)
                        .ok_or_else(|| unsupported("tile container index"))?;
                    let c = c
                        .try_borrow()
                        .map_err(|_| RuntimeHostError::Borrowed("tile container items"))?;
                    self.items.queue_remove_all(c.items.iter().cloned());
                    if c.kind != "floor" {
                        pz_lua_api::item_sound::remove_items(c.items.iter().cloned());
                    }
                }
                // One nobody opened has no live items to stop.
            }
            WorldCall::UnregisterEntity => {
                if obj
                    .try_borrow()
                    .map_err(|_| RuntimeHostError::Borrowed("map entity registration"))?
                    .added_to_entity_manager
                {
                    return Err(unsupported("removing a registered map entity"));
                }
            }
            // The render highlight/outline pass reads the geometry snapshot.
            // Its retained square is refreshed as soon as detach finishes.
            WorldCall::UnregisterHighlight => {}
            // What the rest would tell keeps no list of the objects of its
            // own: lamps and room switches are looked for again in a chunk
            // that changed, and so are hearths and their heat; a radio's
            // device goes when its object does; and ambient sounds are not
            // tied to one.
            _ => {}
        }
        Ok(())
    }
}
