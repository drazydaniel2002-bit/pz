//! A list that nearly every character has just like the others.
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

/// A `Vec` that is one and the same for those who have not changed theirs:
/// a horde has thousands, and what is only the player's in practice (body
/// parts, moodles, traits) was a tenth of its memory. Whoever writes to it
/// gets one of its own.
#[derive(Debug)]
pub struct Alike<T>(Rc<Vec<T>>);

impl<T> Alike<T> {
    /// Whether it is the very same list.
    pub fn is_shared_with(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl<T> Clone for Alike<T> {
    fn clone(&self) -> Self {
        Alike(self.0.clone())
    }
}

impl<T> Default for Alike<T> {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl<T> From<Vec<T>> for Alike<T> {
    fn from(list: Vec<T>) -> Self {
        Alike(Rc::new(list))
    }
}

impl<T> FromIterator<T> for Alike<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        iter.into_iter().collect::<Vec<T>>().into()
    }
}

impl<T> Deref for Alike<T> {
    type Target = Vec<T>;
    fn deref(&self) -> &Vec<T> {
        &self.0
    }
}

impl<T: Clone> DerefMut for Alike<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        Rc::make_mut(&mut self.0)
    }
}

impl<'a, T> IntoIterator for &'a Alike<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a, T: Clone> IntoIterator for &'a mut Alike<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_writes_gets_its_own() {
        let one: Alike<i32> = vec![1, 2, 3].into();
        let mut other = one.clone();
        assert!(other.is_shared_with(&one) && other.iter().sum::<i32>() == 6);
        other[1] = 7;
        assert!(!other.is_shared_with(&one));
        assert_eq!((&one[..], &other[..]), (&[1, 2, 3][..], &[1, 7, 3][..]));
    }
}
