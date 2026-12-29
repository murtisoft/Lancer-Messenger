//! Decoded avatar pictures by person, so that rows and messages do not read and decode them again.

use std::{
    cell::RefCell,
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
};

use lancer_core::identity::UserId;

use crate::view_data::avatar_image;

#[derive(Default)]
pub struct AvatarImages(RefCell<HashMap<UserId, (Option<u64>, slint::Image)>>);

impl AvatarImages {
    /// The picture of `id`: of the `live` bytes when there are any, else the one already held, else what
    /// `load` reads.
    pub fn get(&self, id: &UserId, live: Option<&[u8]>, load: impl FnOnce() -> Option<Vec<u8>>) -> slint::Image {
        let hash = live.map(|bytes| {
            let mut hasher = DefaultHasher::new();
            bytes.hash(&mut hasher);
            hasher.finish()
        });
        if let Some((held, image)) = self.0.borrow().get(id) {
            if hash.is_none() || *held == hash {
                return image.clone();
            }
        }
        let image = match live {
            Some(bytes) => avatar_image(Some(bytes)),
            None => avatar_image(load().as_deref()),
        };
        self.0.borrow_mut().insert(id.clone(), (hash, image.clone()));
        image
    }

    /// The person's avatar changed or was removed.
    pub fn forget(&self, id: &UserId) {
        self.0.borrow_mut().remove(id);
    }
}
