//! Deterministic ids: the same Drupal entity always becomes the same UUID.
//!
//! Drupal ids are integers and machine names; Trovato's are UUIDs. A rerun must
//! produce the same ids or a second import would duplicate everything. Each id
//! is a version 5 UUID over a namespace derived from the site key, named by
//! entity type and Drupal id.

use uuid::Uuid;

/// The id space of one Drupal site.
#[derive(Debug, Clone, Copy)]
pub struct IdSpace {
    namespace: Uuid,
}

impl IdSpace {
    /// The id space for `site_key`.
    pub fn new(site_key: &str) -> Self {
        let namespace = Uuid::new_v5(
            &Uuid::NAMESPACE_URL,
            format!("trovato:drupal-migrator:{site_key}").as_bytes(),
        );
        Self { namespace }
    }

    /// The UUID of Drupal entity `drupal_id` of `entity_type`.
    pub fn id(&self, entity_type: &str, drupal_id: &str) -> Uuid {
        Uuid::new_v5(
            &self.namespace,
            format!("{entity_type}:{drupal_id}").as_bytes(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_inputs_same_id() {
        let a = IdSpace::new("site");
        let b = IdSpace::new("site");
        assert_eq!(a.id("role", "editor"), b.id("role", "editor"));
    }

    #[test]
    fn site_type_and_id_each_change_it() {
        let a = IdSpace::new("site");
        let base = a.id("role", "editor");
        assert_ne!(base, IdSpace::new("other").id("role", "editor"));
        assert_ne!(base, a.id("user", "editor"));
        assert_ne!(base, a.id("role", "writer"));
    }
}
