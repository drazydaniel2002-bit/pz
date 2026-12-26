//! What a `FluidContainer` does when it is poured, drunk from or emptied.
//!
//! Every change leaves `cache_invalidated` set; the owner of the component
//! recalculates and tells the item or the object afterwards.

use pz_scripts::objects::definitions::{FluidCategory, FluidType};

use crate::context::{EntityContext, Lookup};
use crate::fluids::{FluidConsume, FluidContainer, FluidInstance, FluidRef, SealedFluidProperties};

/// Below this there is nothing left of a fluid.
const DROP: f32 = 1.0e-4;

impl FluidRef {
    /// `Fluid.Get(name)`, without asking whether the fluid is registered.
    pub fn named(name: &str) -> FluidRef {
        match FluidType::from_name_lower(name) {
            Some(t) if t != FluidType::Modded && t != FluidType::None => FluidRef::Type(t.id()),
            _ => FluidRef::Modded(name.to_string()),
        }
    }

    pub fn of(kind: FluidType) -> FluidRef {
        FluidRef::Type(kind.id())
    }

    /// `getFluidTypeString()`.
    pub fn name(&self) -> String {
        match self {
            FluidRef::Type(id) => crate::fluids::fluid_type_from_id(*id).map_or(String::new(), |t| t.name().to_string()),
            FluidRef::Modded(name) => name.clone(),
        }
    }
}

/// The properties of `amount` litres of a fluid.
fn properties_of(fluid: &FluidRef, amount: f32, ctx: &dyn EntityContext) -> SealedFluidProperties {
    let mut p = SealedFluidProperties::default();
    if let Lookup::Found(Some(values)) = ctx.fluid_properties(fluid) {
        p.add_scaled(&values, amount);
        p.food_sickness_change = (values.food_sickness_change as f32 * amount) as i32;
    }
    p
}

impl SealedFluidProperties {
    /// `addFromMultiplied`; the sickness change is the caller's.
    pub fn add_scaled(&mut self, values: &SealedFluidProperties, amount: f32) {
        crate::runtime_fluid::add_properties(self, values, amount);
    }
}

impl FluidConsume {
    /// `combineWith(other)`.
    pub fn combine(&mut self, other: &FluidConsume) {
        self.amount += other.amount;
        self.poison_level = self.poison_level.max(other.poison_level);
        self.properties.add_scaled(&other.properties, 1.0);
        self.properties.food_sickness_change += other.properties.food_sickness_change;
    }
}

impl FluidContainer {
    /// `getPrimaryFluid()`: the one there is most of.
    pub fn primary(&self) -> Option<&FluidInstance> {
        let mut most: Option<&FluidInstance> = None;
        for f in &self.fluids {
            if most.is_none_or(|m| f.amount > m.amount) {
                most = Some(f);
            }
        }
        most
    }

    /// `getSpecificFluidAmount(fluid)`.
    pub fn amount_of(&self, fluid: &FluidRef) -> f32 {
        self.fluids.iter().filter(|f| f.fluid.as_ref() == Some(fluid)).map(|f| f.amount).sum()
    }

    /// Whether every fluid in it is of the category; nothing is of none.
    pub fn all_of(&self, category: FluidCategory, ctx: &dyn EntityContext) -> bool {
        !self.fluids.is_empty() && self.fluids.iter().all(|f| is_category(f, category, ctx))
    }

    pub fn any_of(&self, category: FluidCategory, ctx: &dyn EntityContext) -> bool {
        self.fluids.iter().any(|f| is_category(f, category, ctx))
    }

    /// Takes up to `amount` litres out, a share of each fluid.
    pub fn take(&mut self, amount: f32) -> Vec<FluidInstance> {
        let total = self.amount();
        let amount = amount.min(total);
        if amount <= 0.0 {
            return Vec::new();
        }
        self.cache_invalidated = true;
        if total - amount < DROP {
            return std::mem::take(&mut self.fluids);
        }
        let share = amount / total;
        let out = self
            .fluids
            .iter_mut()
            .map(|f| {
                let mut part = f.clone();
                part.amount = f.amount * share;
                f.amount -= part.amount;
                part
            })
            .collect();
        self.fluids.retain(|f| f.amount >= DROP);
        out
    }

    /// `removeFluid(amount, true)`: what whoever drank it has taken in. The
    /// poison level is the caller's (it needs the fluid's script).
    pub fn consume(&mut self, amount: f32, ctx: &dyn EntityContext) -> FluidConsume {
        let mut out = FluidConsume::default();
        for part in self.take(amount) {
            out.amount += part.amount;
            if let Some(fluid) = &part.fluid {
                let p = properties_of(fluid, part.amount, ctx);
                out.properties.add_scaled(&p, 1.0);
                out.properties.food_sickness_change += p.food_sickness_change;
            }
        }
        out
    }

    /// `adjustAmount(amount)`: the same mixture, up or down to an amount.
    pub fn adjust_amount(&mut self, amount: f32) {
        let amount = amount.clamp(0.0, self.capacity);
        let total = self.amount();
        if total <= 0.0 {
            return;
        }
        for f in &mut self.fluids {
            f.amount *= amount / total;
        }
        self.fluids.retain(|f| f.amount >= DROP);
        self.cache_invalidated = true;
    }

    /// `adjustSpecificFluidAmount(fluid, amount)`: only a fluid it holds.
    pub fn adjust_amount_of(&mut self, fluid: &FluidRef, amount: f32) {
        let others = self.amount() - self.amount_of(fluid);
        let amount = amount.clamp(0.0, (self.capacity - others).max(0.0));
        if let Some(f) = self.fluids.iter_mut().find(|f| f.fluid.as_ref() == Some(fluid)) {
            f.amount = amount;
        }
        self.fluids.retain(|f| f.amount >= DROP);
        self.cache_invalidated = true;
    }

    /// `CanTransfer(source, target)`.
    pub fn can_pour_into(&self, target: &FluidContainer, ctx: &dyn EntityContext) -> bool {
        !self.fluids.is_empty()
            && !target.is_full()
            && self.fluids.iter().filter_map(|f| f.fluid.as_ref()).all(|f| target.can_add_fluid(f, ctx))
    }

    /// `Transfer(source, target, amount, keepSource)`; returns the litres
    /// that went over.
    pub fn pour_into(&mut self, target: &mut FluidContainer, amount: f32, keep: bool, ctx: &dyn EntityContext) -> f32 {
        if !self.can_pour_into(target, ctx) {
            return 0.0;
        }
        let amount = amount.min(self.amount()).min(target.capacity - target.amount());
        if amount <= 0.0 {
            return 0.0;
        }
        let parts = if keep { self.clone().take(amount) } else { self.take(amount) };
        for part in parts {
            if let Some(fluid) = part.fluid {
                target.add_fluid(fluid, part.custom_color, part.amount, ctx);
            }
        }
        amount
    }
}

fn is_category(f: &FluidInstance, category: FluidCategory, ctx: &dyn EntityContext) -> bool {
    let info = match &f.fluid {
        Some(FluidRef::Type(id)) => ctx.fluid_by_id(*id),
        Some(FluidRef::Modded(name)) => ctx.fluid_by_name(name),
        None => return false,
    };
    matches!(info, Lookup::Found(info) if info.categories.contains(&category))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{BasicContext, FluidInfo};
    use crate::fluids::FluidRegistry;

    fn context() -> BasicContext {
        let mut fluids = FluidRegistry::default();
        for (kind, categories, thirst) in [
            (FluidType::Water, vec![FluidCategory::Water, FluidCategory::Beverage], -0.5),
            (FluidType::TaintedWater, vec![FluidCategory::Water], -0.5),
            (FluidType::Petrol, vec![FluidCategory::Fuel], 0.0),
        ] {
            let info = FluidInfo { name: kind.name().into(), color: [1.0; 4], categories, ..Default::default() };
            fluids.insert(Some(kind.id()), info);
            let p = SealedFluidProperties { thirst_change: thirst, ..Default::default() };
            fluids.set_properties(kind.name(), Some(p));
        }
        BasicContext { fluids: Some(fluids), ..Default::default() }
    }

    fn holding(capacity: f32, fluids: &[(FluidType, f32)], ctx: &BasicContext) -> FluidContainer {
        let mut c = FluidContainer { capacity, ..Default::default() };
        for (kind, amount) in fluids {
            c.add_fluid(FluidRef::of(*kind), None, *amount, ctx);
        }
        c
    }

    #[test]
    fn drinking_takes_a_share_of_the_mixture() {
        let ctx = context();
        let mut c = holding(2.0, &[(FluidType::Water, 0.75), (FluidType::TaintedWater, 0.25)], &ctx);
        assert_eq!(c.primary().unwrap().fluid, Some(FluidRef::of(FluidType::Water)));
        let drunk = c.consume(0.5, &ctx);
        assert!((drunk.amount - 0.5).abs() < 1e-5);
        assert!((drunk.properties.thirst_change + 0.25).abs() < 1e-5);
        assert!((c.amount_of(&FluidRef::of(FluidType::Water)) - 0.375).abs() < 1e-5);
        assert!(c.all_of(FluidCategory::Water, &ctx) && !c.any_of(FluidCategory::Fuel, &ctx));
        // The last drop leaves nothing behind.
        c.consume(9.0, &ctx);
        assert!(c.fluids.is_empty());
    }

    #[test]
    fn pouring_stops_at_the_brim_and_can_keep_the_source() {
        let ctx = context();
        let mut from = holding(5.0, &[(FluidType::Water, 5.0)], &ctx);
        let mut to = holding(1.0, &[(FluidType::Water, 0.4)], &ctx);
        assert!((from.pour_into(&mut to, 3.0, false, &ctx) - 0.6).abs() < 1e-5);
        assert!((from.amount() - 4.4).abs() < 1e-5 && to.is_full());
        assert_eq!(from.pour_into(&mut to, 1.0, false, &ctx), 0.0);
        let mut other = holding(1.0, &[], &ctx);
        from.pour_into(&mut other, 1.0, true, &ctx);
        assert!((from.amount() - 4.4).abs() < 1e-5 && other.is_full());
        other.adjust_amount(0.5);
        assert!((other.amount() - 0.5).abs() < 1e-5);
        other.input_locked = true;
        assert!(!from.can_pour_into(&other, &ctx));
    }
}
