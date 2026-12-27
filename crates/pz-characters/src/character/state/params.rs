//! `State.Param` and the character's state-machine parameter maps
//! (`StateMachineComponent.stateMachineParams`, read through
//! `IsoGameCharacter.getStateMachineParams(stateClass)`).

use std::any::Any;

use super::StateId;

/// `State.Param<T>`: a typed key owned by one state class, with the value
/// `get` stores when the key is missing (`computeIfAbsent`).
pub struct Param<T: 'static> {
    /// `fromClazz`.
    pub state: StateId,
    /// `name`.
    pub name: &'static str,
    /// The default supplier.
    pub default: fn() -> T,
}

impl<T: 'static> Clone for Param<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: 'static> Copy for Param<T> {}

impl<T: Clone + 'static> Param<T> {
    pub const fn new(state: StateId, name: &'static str, default: fn() -> T) -> Self {
        Param { state, name, default }
    }

    /// `get(owner)`: the stored value, storing the default first when
    /// missing.
    pub fn get(&self, params: &mut StateParams) -> T {
        self.get_or(params, self.default)
    }

    /// `get(owner, defaultSupplier)`.
    pub fn get_or(&self, params: &mut StateParams, default: impl FnOnce() -> T) -> T {
        let map = params.map_mut(self.state);
        let at = match map.position(self.name) {
            Some(at) => at,
            None => {
                map.0.push((self.name, Box::new(default())));
                map.0.len() - 1
            }
        };
        let v = &mut map.0[at].1;
        match v.downcast_ref::<T>() {
            Some(t) => t.clone(),
            // A value of another type under the same name: the original's
            // unchecked cast would throw; keep the default.
            None => {
                let d = (self.default)();
                *v = Box::new(d.clone());
                d
            }
        }
    }

    /// The stored value without storing the default.
    pub fn peek(&self, params: &StateParams) -> Option<T> {
        let map = params.map(self.state)?;
        map.0[map.position(self.name)?].1.downcast_ref::<T>().cloned()
    }

    /// `set(owner, value)`.
    pub fn set(&self, params: &mut StateParams, v: T) {
        let map = params.map_mut(self.state);
        match map.position(self.name) {
            // Over the last one when it can: most are set on every turn.
            Some(at) => match map.0[at].1.downcast_mut::<T>() {
                Some(old) => *old = v,
                None => map.0[at].1 = Box::new(v),
            },
            None => map.0.push((self.name, Box::new(v))),
        }
    }

    /// `remove(owner)`.
    pub fn remove(&self, params: &mut StateParams) -> Option<T> {
        let at = params.position(self.state)?;
        let map = &mut params.maps[at].1;
        let v = map.0.remove(map.position(self.name)?).1;
        v.downcast::<T>().ok().map(|b| *b)
    }
}

/// The parameters of one state class: a handful, asked for by every zombie
/// on every turn, so they are in a list.
#[derive(Default)]
struct Values(Vec<(&'static str, Box<dyn Any>)>);

/// Nearly always the very same text, not another one that says the same.
fn same(a: &str, b: &str) -> bool {
    std::ptr::eq(a, b) || a == b
}

impl Values {
    fn position(&self, name: &str) -> Option<usize> {
        self.0.iter().position(|(n, _)| same(n, name))
    }
}

/// The per-character parameter maps, one per state class.
#[derive(Default)]
pub struct StateParams {
    maps: Vec<(StateId, Values)>,
}

impl std::fmt::Debug for StateParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut m = f.debug_map();
        for (k, v) in &self.maps {
            m.entry(&k.0, &v.0.iter().map(|(n, _)| n).collect::<Vec<_>>());
        }
        m.finish()
    }
}

impl StateParams {
    fn position(&self, state: StateId) -> Option<usize> {
        self.maps.iter().position(|(s, _)| same(s.0, state.0))
    }

    fn map(&self, state: StateId) -> Option<&Values> {
        self.position(state).map(|i| &self.maps[i].1)
    }

    fn map_mut(&mut self, state: StateId) -> &mut Values {
        let at = self.position(state).unwrap_or_else(|| {
            self.maps.push((state, Values::default()));
            self.maps.len() - 1
        });
        &mut self.maps[at].1
    }

    /// `IsoGameCharacter.clear(stateClass)`.
    pub fn clear(&mut self, state: StateId) {
        if let Some(at) = self.position(state) {
            self.maps[at].1.0.clear();
        }
    }

    /// Whether `state` has a value under `name`.
    pub fn contains(&self, state: StateId, name: &str) -> bool {
        self.map(state).is_some_and(|m| m.position(name).is_some())
    }

    /// The number of values stored for `state`.
    pub fn len(&self, state: StateId) -> usize {
        self.map(state).map_or(0, |m| m.0.len())
    }

    pub fn is_empty(&self, state: StateId) -> bool {
        self.len(state) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: StateId = StateId("t.S");
    const A: Param<i32> = Param::new(S, "a", || 7);
    const B: Param<Option<String>> = Param::new(S, "b", || None);

    #[test]
    fn get_stores_the_default() {
        let mut p = StateParams::default();
        assert_eq!(A.peek(&p), None);
        assert_eq!(A.get(&mut p), 7);
        assert_eq!(A.peek(&p), Some(7));
        A.set(&mut p, 3);
        assert_eq!(A.get_or(&mut p, || 9), 3);
        assert_eq!(B.get(&mut p), None);
        B.set(&mut p, Some("x".into()));
        assert_eq!(p.len(S), 2);
        assert_eq!(B.remove(&mut p), Some(Some("x".into())));
        p.clear(S);
        assert!(p.is_empty(S));
        assert_eq!(A.get_or(&mut p, || 9), 9);
    }
}
