//! Menu system for route and navigation management.
//!
//! Menus are collected from plugins via the `tap_menu` tap and provide:
//! - Route definitions for the HTTP router
//! - Navigation structure for admin/frontend
//! - Permission requirements per route

pub mod docs;
pub mod entries;
pub mod item_links;
pub mod link_path;
pub mod navigation;
mod registry;

pub use navigation::{MenuTreeLink, SiteMenus, clear_local_config_menus, invalidate_config_menus};
pub(crate) use registry::viewer_may_see;
pub use registry::{
    MenuDefinition, MenuRegistry, MenuRejection, RouteMatch, has_route_parameter,
    is_route_parameter, nav_entry_for,
};
