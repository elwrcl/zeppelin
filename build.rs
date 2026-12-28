//! generates the `proto.rs` tables from the protocol xml files.

use roxmltree::{Document, Node};
use std::fmt::Write;
use std::path::PathBuf;

const PROTOCOLS: [&str; 24] = [
    "protocols/wayland.xml",
    "protocols/xdg-shell.xml",
    "protocols/linux-dmabuf-v1.xml",
    "protocols/cursor-shape-v1.xml",
    "protocols/xdg-output-unstable-v1.xml",
    "protocols/xdg-decoration-unstable-v1.xml",
    "protocols/server-decoration.xml",
    "protocols/viewporter.xml",
    "protocols/pointer-constraints-unstable-v1.xml",
    "protocols/relative-pointer-unstable-v1.xml",
    "protocols/primary-selection-unstable-v1.xml",
    "protocols/xdg-activation-v1.xml",
    "protocols/wlr-layer-shell-unstable-v1.xml",
    "protocols/wlr-foreign-toplevel-management-unstable-v1.xml",
    "protocols/ext-foreign-toplevel-list-v1.xml",
    "protocols/ext-workspace-v1.xml",
    "protocols/ext-data-control-v1.xml",
    "protocols/ext-image-capture-source-v1.xml",
    "protocols/ext-image-copy-capture-v1.xml",
    "protocols/wlr-output-power-management-unstable-v1.xml",
    "protocols/ext-session-lock-v1.xml",
    "protocols/ext-idle-notify-v1.xml",
    "protocols/idle-inhibit-unstable-v1.xml",
    "protocols/wlr-gamma-control-unstable-v1.xml",
];

/// (interface, request) -> handler path. a request not in the list is an `invalid_method` error.
const HANDLERS: &[(&str, &str, &str)] = &[
    (
        "ext_session_lock_manager_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    ("ext_session_lock_manager_v1", "lock", "crate::lock::lock"),
    ("ext_session_lock_v1", "destroy", "crate::lock::destroy"),
    (
        "ext_session_lock_v1",
        "get_lock_surface",
        "crate::lock::get_surface",
    ),
    (
        "ext_session_lock_v1",
        "unlock_and_destroy",
        "crate::lock::unlock",
    ),
    (
        "ext_session_lock_surface_v1",
        "destroy",
        "crate::lock::surface_destroy",
    ),
    (
        "ext_session_lock_surface_v1",
        "ack_configure",
        "crate::lock::ack",
    ),
    ("ext_idle_notifier_v1", "destroy", "crate::asm::zp_noop"),
    (
        "ext_idle_notifier_v1",
        "get_idle_notification",
        "crate::idle::get",
    ),
    (
        "ext_idle_notifier_v1",
        "get_input_idle_notification",
        "crate::idle::get_input",
    ),
    (
        "ext_idle_notification_v1",
        "destroy",
        "crate::idle::destroy",
    ),
    (
        "zwp_idle_inhibit_manager_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "zwp_idle_inhibit_manager_v1",
        "create_inhibitor",
        "crate::idle::inhibit",
    ),
    (
        "zwp_idle_inhibitor_v1",
        "destroy",
        "crate::idle::inhibitor_destroy",
    ),
    (
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "create_source",
        "crate::capture::window_source",
    ),
    (
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "ext_image_capture_source_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "ext_output_image_capture_source_manager_v1",
        "create_source",
        "crate::capture::output_source",
    ),
    (
        "ext_output_image_capture_source_manager_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "ext_image_copy_capture_manager_v1",
        "create_session",
        "crate::capture::create_session",
    ),
    (
        "ext_image_copy_capture_manager_v1",
        "create_pointer_cursor_session",
        "crate::capture::cursor_session",
    ),
    (
        "ext_image_copy_capture_manager_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "ext_image_copy_capture_session_v1",
        "create_frame",
        "crate::capture::create_frame",
    ),
    (
        "ext_image_copy_capture_session_v1",
        "destroy",
        "crate::capture::session_destroy",
    ),
    (
        "ext_image_copy_capture_frame_v1",
        "destroy",
        "crate::capture::frame_destroy",
    ),
    (
        "ext_image_copy_capture_frame_v1",
        "attach_buffer",
        "crate::capture::attach_buffer",
    ),
    (
        "ext_image_copy_capture_frame_v1",
        "damage_buffer",
        "crate::capture::damage_buffer",
    ),
    (
        "ext_image_copy_capture_frame_v1",
        "capture",
        "crate::capture::capture",
    ),
    (
        "ext_image_copy_capture_cursor_session_v1",
        "get_capture_session",
        "crate::capture::cursor_capture",
    ),
    (
        "ext_image_copy_capture_cursor_session_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    ("wl_display", "sync", "crate::server::display_sync"),
    (
        "wl_display",
        "get_registry",
        "crate::server::display_get_registry",
    ),
    ("wl_registry", "bind", "crate::server::registry_bind"),
    ("wl_compositor", "create_surface", "crate::surface::create"),
    ("wl_compositor", "create_region", "crate::region::create"),
    (
        "zwp_pointer_constraints_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "zwp_pointer_constraints_v1",
        "lock_pointer",
        "crate::constraints::lock",
    ),
    (
        "zwp_pointer_constraints_v1",
        "confine_pointer",
        "crate::constraints::confine",
    ),
    (
        "zwp_locked_pointer_v1",
        "destroy",
        "crate::constraints::destroy",
    ),
    (
        "zwp_locked_pointer_v1",
        "set_cursor_position_hint",
        "crate::constraints::set_hint",
    ),
    (
        "zwp_locked_pointer_v1",
        "set_region",
        "crate::constraints::set_region",
    ),
    (
        "zwp_confined_pointer_v1",
        "destroy",
        "crate::constraints::destroy",
    ),
    (
        "zwp_confined_pointer_v1",
        "set_region",
        "crate::constraints::set_region",
    ),
    (
        "zwp_relative_pointer_manager_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "zwp_relative_pointer_manager_v1",
        "get_relative_pointer",
        "crate::constraints::get_relative",
    ),
    (
        "zwp_relative_pointer_v1",
        "destroy",
        "crate::constraints::drop_relative",
    ),
    ("wl_subcompositor", "destroy", "crate::asm::zp_noop"),
    (
        "wl_subcompositor",
        "get_subsurface",
        "crate::tree::get_subsurface",
    ),
    ("wl_subsurface", "destroy", "crate::tree::destroy"),
    ("wl_subsurface", "set_position", "crate::tree::set_position"),
    ("wl_subsurface", "place_above", "crate::tree::place_above"),
    ("wl_subsurface", "place_below", "crate::tree::place_below"),
    ("wl_subsurface", "set_sync", "crate::tree::set_sync"),
    ("wl_subsurface", "set_desync", "crate::tree::set_desync"),
    (
        "zwp_primary_selection_device_manager_v1",
        "create_source",
        "crate::data_device::primary_source",
    ),
    (
        "zwp_primary_selection_device_manager_v1",
        "get_device",
        "crate::data_device::primary_device",
    ),
    (
        "zwp_primary_selection_device_manager_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "zwp_primary_selection_device_v1",
        "set_selection",
        "crate::data_device::set_primary",
    ),
    (
        "zwp_primary_selection_device_v1",
        "destroy",
        "crate::data_device::device_release",
    ),
    (
        "zwp_primary_selection_offer_v1",
        "receive",
        "crate::data_device::receive",
    ),
    (
        "zwp_primary_selection_offer_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "zwp_primary_selection_source_v1",
        "offer",
        "crate::data_device::source_offer",
    ),
    (
        "zwp_primary_selection_source_v1",
        "destroy",
        "crate::data_device::source_destroy",
    ),
    ("xdg_activation_v1", "destroy", "crate::asm::zp_noop"),
    (
        "xdg_activation_v1",
        "get_activation_token",
        "crate::activation::get_token",
    ),
    (
        "xdg_activation_v1",
        "activate",
        "crate::activation::activate",
    ),
    (
        "xdg_activation_token_v1",
        "set_serial",
        "crate::activation::set_serial",
    ),
    (
        "xdg_activation_token_v1",
        "set_app_id",
        "crate::activation::set_hint",
    ),
    (
        "xdg_activation_token_v1",
        "set_surface",
        "crate::activation::set_hint",
    ),
    (
        "xdg_activation_token_v1",
        "commit",
        "crate::activation::commit",
    ),
    (
        "xdg_activation_token_v1",
        "destroy",
        "crate::activation::token_destroy",
    ),
    (
        "zwlr_layer_shell_v1",
        "get_layer_surface",
        "crate::layer::get_surface",
    ),
    (
        "zwlr_output_power_manager_v1",
        "get_output_power",
        "crate::power::get_power",
    ),
    (
        "zwlr_output_power_manager_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    ("zwlr_output_power_v1", "set_mode", "crate::power::set_mode"),
    (
        "zwlr_gamma_control_manager_v1",
        "get_gamma_control",
        "crate::gamma::get",
    ),
    (
        "zwlr_gamma_control_manager_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    ("zwlr_gamma_control_v1", "set_gamma", "crate::gamma::set"),
    ("zwlr_gamma_control_v1", "destroy", "crate::gamma::destroy"),
    ("zwlr_output_power_v1", "destroy", "crate::power::destroy"),
    ("zwlr_layer_shell_v1", "destroy", "crate::asm::zp_noop"),
    (
        "zwlr_layer_surface_v1",
        "set_size",
        "crate::layer::set_size",
    ),
    (
        "zwlr_layer_surface_v1",
        "set_anchor",
        "crate::layer::set_anchor",
    ),
    (
        "zwlr_layer_surface_v1",
        "set_exclusive_zone",
        "crate::layer::set_zone",
    ),
    (
        "zwlr_layer_surface_v1",
        "set_margin",
        "crate::layer::set_margin",
    ),
    (
        "zwlr_layer_surface_v1",
        "set_keyboard_interactivity",
        "crate::layer::set_keyboard",
    ),
    (
        "zwlr_layer_surface_v1",
        "get_popup",
        "crate::layer::get_popup",
    ),
    (
        "zwlr_layer_surface_v1",
        "ack_configure",
        "crate::layer::ack",
    ),
    ("zwlr_layer_surface_v1", "destroy", "crate::layer::destroy"),
    (
        "zwlr_layer_surface_v1",
        "set_layer",
        "crate::layer::set_layer",
    ),
    (
        "ext_foreign_toplevel_list_v1",
        "stop",
        "crate::toplevels::stop_ext",
    ),
    (
        "ext_foreign_toplevel_list_v1",
        "destroy",
        "crate::toplevels::list_destroy",
    ),
    (
        "ext_foreign_toplevel_handle_v1",
        "destroy",
        "crate::toplevels::handle_destroy",
    ),
    (
        "zwlr_foreign_toplevel_manager_v1",
        "stop",
        "crate::toplevels::stop_wlr",
    ),
    (
        "zwlr_foreign_toplevel_handle_v1",
        "set_maximized",
        "crate::toplevels::set_maximized",
    ),
    (
        "zwlr_foreign_toplevel_handle_v1",
        "unset_maximized",
        "crate::toplevels::unset_maximized",
    ),
    (
        "zwlr_foreign_toplevel_handle_v1",
        "activate",
        "crate::toplevels::activate",
    ),
    (
        "zwlr_foreign_toplevel_handle_v1",
        "close",
        "crate::toplevels::close",
    ),
    (
        "zwlr_foreign_toplevel_handle_v1",
        "set_fullscreen",
        "crate::toplevels::set_fullscreen",
    ),
    (
        "zwlr_foreign_toplevel_handle_v1",
        "unset_fullscreen",
        "crate::toplevels::unset_fullscreen",
    ),
    (
        "zwlr_foreign_toplevel_handle_v1",
        "set_minimized",
        "crate::asm::zp_noop",
    ),
    (
        "zwlr_foreign_toplevel_handle_v1",
        "unset_minimized",
        "crate::asm::zp_noop",
    ),
    (
        "zwlr_foreign_toplevel_handle_v1",
        "set_rectangle",
        "crate::asm::zp_noop",
    ),
    (
        "zwlr_foreign_toplevel_handle_v1",
        "destroy",
        "crate::toplevels::handle_destroy",
    ),
    (
        "ext_workspace_manager_v1",
        "commit",
        "crate::workspaces::commit",
    ),
    (
        "ext_workspace_manager_v1",
        "stop",
        "crate::workspaces::stop",
    ),
    (
        "ext_workspace_group_handle_v1",
        "create_workspace",
        "crate::asm::zp_noop",
    ),
    (
        "ext_workspace_group_handle_v1",
        "destroy",
        "crate::workspaces::group_destroy",
    ),
    (
        "ext_workspace_handle_v1",
        "destroy",
        "crate::workspaces::handle_destroy",
    ),
    (
        "ext_workspace_handle_v1",
        "activate",
        "crate::workspaces::activate",
    ),
    (
        "ext_workspace_handle_v1",
        "deactivate",
        "crate::asm::zp_noop",
    ),
    ("ext_workspace_handle_v1", "assign", "crate::asm::zp_noop"),
    ("ext_workspace_handle_v1", "remove", "crate::asm::zp_noop"),
    (
        "ext_data_control_manager_v1",
        "create_data_source",
        "crate::data_device::control_source",
    ),
    (
        "ext_data_control_manager_v1",
        "get_data_device",
        "crate::data_device::control_device",
    ),
    (
        "ext_data_control_manager_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "ext_data_control_device_v1",
        "set_selection",
        "crate::data_device::control_set",
    ),
    (
        "ext_data_control_device_v1",
        "set_primary_selection",
        "crate::data_device::control_set_primary",
    ),
    (
        "ext_data_control_device_v1",
        "destroy",
        "crate::data_device::device_release",
    ),
    (
        "ext_data_control_source_v1",
        "offer",
        "crate::data_device::control_offer",
    ),
    (
        "ext_data_control_source_v1",
        "destroy",
        "crate::data_device::source_destroy",
    ),
    (
        "ext_data_control_offer_v1",
        "receive",
        "crate::data_device::control_receive",
    ),
    (
        "ext_data_control_offer_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    ("wl_region", "destroy", "crate::region::destroy"),
    ("wl_region", "add", "crate::region::add"),
    ("wl_region", "subtract", "crate::region::subtract"),
    ("wp_viewporter", "destroy", "crate::asm::zp_noop"),
    ("wp_viewporter", "get_viewport", "crate::viewport::create"),
    ("wp_viewport", "destroy", "crate::viewport::destroy"),
    ("wp_viewport", "set_source", "crate::viewport::set_source"),
    (
        "wp_viewport",
        "set_destination",
        "crate::viewport::set_destination",
    ),
    ("wl_surface", "destroy", "crate::surface::destroy"),
    ("wl_surface", "attach", "crate::asm::zp_surface_attach"),
    ("wl_surface", "damage", "crate::asm::zp_surface_damage"),
    (
        "wl_surface",
        "damage_buffer",
        "crate::asm::zp_surface_damage_buffer",
    ),
    ("wl_surface", "frame", "crate::asm::zp_surface_frame"),
    ("wl_surface", "set_opaque_region", "crate::asm::zp_noop"),
    ("wl_surface", "set_input_region", "crate::region::set_input"),
    ("wl_surface", "commit", "crate::asm::zp_surface_commit"),
    (
        "wl_surface",
        "set_buffer_transform",
        "crate::asm::zp_surface_set_buffer_transform",
    ),
    (
        "wl_surface",
        "set_buffer_scale",
        "crate::asm::zp_surface_set_buffer_scale",
    ),
    ("wl_buffer", "destroy", "crate::asm::zp_buffer_destroy"),
    ("wl_shm", "create_pool", "crate::shm::create_pool"),
    ("wl_shm_pool", "create_buffer", "crate::shm::create_buffer"),
    ("wl_shm_pool", "destroy", "crate::shm::pool_destroy"),
    ("wl_shm_pool", "resize", "crate::shm::pool_resize"),
    ("zwp_linux_dmabuf_v1", "destroy", "crate::asm::zp_noop"),
    (
        "zwp_linux_dmabuf_v1",
        "create_params",
        "crate::dmabuf::create_params",
    ),
    (
        "zwp_linux_dmabuf_v1",
        "get_default_feedback",
        "crate::dmabuf::get_feedback",
    ),
    (
        "zwp_linux_dmabuf_v1",
        "get_surface_feedback",
        "crate::dmabuf::get_surface_feedback",
    ),
    (
        "zwp_linux_buffer_params_v1",
        "destroy",
        "crate::dmabuf::params_destroy",
    ),
    (
        "zwp_linux_buffer_params_v1",
        "add",
        "crate::dmabuf::params_add",
    ),
    (
        "zwp_linux_buffer_params_v1",
        "create",
        "crate::dmabuf::params_create",
    ),
    (
        "zwp_linux_buffer_params_v1",
        "create_immed",
        "crate::dmabuf::params_create_immed",
    ),
    (
        "zwp_linux_dmabuf_feedback_v1",
        "destroy",
        "crate::dmabuf::feedback_destroy",
    ),
    ("wl_seat", "get_pointer", "crate::seat::get_pointer"),
    ("wl_seat", "get_keyboard", "crate::seat::get_keyboard"),
    ("wl_seat", "get_touch", "crate::seat::get_touch"),
    ("wl_seat", "release", "crate::asm::zp_noop"),
    ("wl_pointer", "set_cursor", "crate::seat::set_cursor"),
    ("wl_pointer", "release", "crate::seat::release_device"),
    ("wl_keyboard", "release", "crate::seat::release_device"),
    (
        "wp_cursor_shape_manager_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "wp_cursor_shape_manager_v1",
        "get_pointer",
        "crate::seat::get_shape_device",
    ),
    (
        "wp_cursor_shape_device_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "wp_cursor_shape_device_v1",
        "set_shape",
        "crate::seat::set_shape",
    ),
    (
        "wl_data_device_manager",
        "create_data_source",
        "crate::data_device::create_source",
    ),
    (
        "wl_data_device_manager",
        "get_data_device",
        "crate::data_device::get_device",
    ),
    (
        "wl_data_source",
        "offer",
        "crate::data_device::source_offer",
    ),
    (
        "wl_data_source",
        "destroy",
        "crate::data_device::source_destroy",
    ),
    (
        "wl_data_source",
        "set_actions",
        "crate::drag::source_actions",
    ),
    ("wl_data_device", "start_drag", "crate::drag::start"),
    (
        "wl_data_device",
        "set_selection",
        "crate::data_device::set_selection",
    ),
    (
        "wl_data_device",
        "release",
        "crate::data_device::device_release",
    ),
    ("wl_data_offer", "accept", "crate::drag::accept"),
    ("wl_data_offer", "receive", "crate::data_device::receive"),
    ("wl_data_offer", "destroy", "crate::drag::offer_destroy"),
    ("wl_data_offer", "finish", "crate::drag::offer_finish"),
    ("wl_data_offer", "set_actions", "crate::drag::offer_actions"),
    ("wl_output", "release", "crate::output::release"),
    ("zxdg_output_manager_v1", "destroy", "crate::asm::zp_noop"),
    (
        "zxdg_output_manager_v1",
        "get_xdg_output",
        "crate::output::get_xdg_output",
    ),
    ("zxdg_output_v1", "destroy", "crate::output::release"),
    (
        "zxdg_decoration_manager_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "zxdg_decoration_manager_v1",
        "get_toplevel_decoration",
        "crate::decoration::get",
    ),
    (
        "zxdg_toplevel_decoration_v1",
        "destroy",
        "crate::asm::zp_noop",
    ),
    (
        "zxdg_toplevel_decoration_v1",
        "set_mode",
        "crate::decoration::set_mode",
    ),
    (
        "zxdg_toplevel_decoration_v1",
        "unset_mode",
        "crate::decoration::set_mode",
    ),
    (
        "xdg_positioner",
        "set_reactive",
        "crate::popup::set_reactive",
    ),
    ("xdg_positioner", "set_parent_size", "crate::asm::zp_noop"),
    (
        "xdg_positioner",
        "set_parent_configure",
        "crate::asm::zp_noop",
    ),
    ("xdg_popup", "reposition", "crate::popup::reposition"),
    (
        "org_kde_kwin_server_decoration_manager",
        "create",
        "crate::decoration::kde_create",
    ),
    (
        "org_kde_kwin_server_decoration",
        "release",
        "crate::asm::zp_noop",
    ),
    (
        "org_kde_kwin_server_decoration",
        "request_mode",
        "crate::decoration::kde_request",
    ),
    ("xdg_wm_base", "destroy", "crate::xdg::wm_base_destroy"),
    (
        "xdg_wm_base",
        "create_positioner",
        "crate::popup::create_positioner",
    ),
    (
        "xdg_wm_base",
        "get_xdg_surface",
        "crate::xdg::get_xdg_surface",
    ),
    ("xdg_wm_base", "pong", "crate::asm::zp_noop"),
    (
        "xdg_positioner",
        "destroy",
        "crate::popup::positioner_destroy",
    ),
    ("xdg_positioner", "set_size", "crate::popup::set_size"),
    (
        "xdg_positioner",
        "set_anchor_rect",
        "crate::popup::set_anchor_rect",
    ),
    ("xdg_positioner", "set_anchor", "crate::popup::set_anchor"),
    ("xdg_positioner", "set_gravity", "crate::popup::set_gravity"),
    (
        "xdg_positioner",
        "set_constraint_adjustment",
        "crate::popup::set_adjustment",
    ),
    ("xdg_positioner", "set_offset", "crate::popup::set_offset"),
    ("xdg_surface", "destroy", "crate::xdg::surface_destroy"),
    ("xdg_surface", "get_toplevel", "crate::xdg::get_toplevel"),
    ("xdg_surface", "get_popup", "crate::popup::get"),
    (
        "xdg_surface",
        "set_window_geometry",
        "crate::xdg::set_window_geometry",
    ),
    ("xdg_surface", "ack_configure", "crate::xdg::ack_configure"),
    ("xdg_toplevel", "destroy", "crate::xdg::role_destroy"),
    ("xdg_toplevel", "set_title", "crate::xdg::set_title"),
    ("xdg_toplevel", "set_app_id", "crate::xdg::set_app_id"),
    ("xdg_toplevel", "set_parent", "crate::xdg::set_parent"),
    ("xdg_toplevel", "show_window_menu", "crate::asm::zp_noop"),
    ("xdg_toplevel", "move", "crate::xdg::start_move"),
    ("xdg_toplevel", "resize", "crate::asm::zp_noop"),
    ("xdg_toplevel", "set_max_size", "crate::xdg::set_max_size"),
    ("xdg_toplevel", "set_min_size", "crate::xdg::set_min_size"),
    ("xdg_toplevel", "set_minimized", "crate::asm::zp_noop"),
    ("xdg_toplevel", "set_maximized", "crate::xdg::set_maximized"),
    (
        "xdg_toplevel",
        "unset_maximized",
        "crate::xdg::unset_maximized",
    ),
    (
        "xdg_toplevel",
        "set_fullscreen",
        "crate::xdg::set_fullscreen",
    ),
    (
        "xdg_toplevel",
        "unset_fullscreen",
        "crate::xdg::unset_fullscreen",
    ),
    ("xdg_popup", "destroy", "crate::xdg::role_destroy"),
    ("xdg_popup", "grab", "crate::popup::grab"),
];

fn children<'a>(n: Node<'a, 'a>, tag: &'static str) -> impl Iterator<Item = Node<'a, 'a>> {
    n.children().filter(move |c| c.has_tag_name(tag))
}

fn name<'a>(n: Node<'a, 'a>) -> &'a str {
    n.attribute("name").expect("name")
}

/// message signature and the interface name for each argument.
fn signature<'a>(msg: Node<'a, 'a>) -> (String, Vec<Option<&'a str>>) {
    let (mut sig, mut types) = (String::new(), Vec::new());
    for arg in children(msg, "arg") {
        let iface = arg.attribute("interface");
        let nullable = arg.attribute("allow-null") == Some("true");
        let letter = match arg.attribute("type").expect("type") {
            "int" => 'i',
            "uint" => 'u',
            "fixed" => 'f',
            "string" => ['s', 'S'][nullable as usize],
            "array" => 'a',
            "fd" => 'h',
            "object" => ['o', 'O'][nullable as usize],
            "new_id" => {
                if iface.is_none() {
                    // wl_registry.bind: the interface name and version come inside the message.
                    sig.push_str("su");
                    types.extend([None, None]);
                }
                'n'
            }
            other => panic!("unknown argument type: {other}"),
        };
        sig.push(letter);
        types.push(iface);
    }
    (sig, types)
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let mut out = String::new();
    let mut events = String::new();
    let mut used = 0;
    // requests to other protocols' interfaces stay untyped.
    let known: Vec<String> = PROTOCOLS
        .iter()
        .flat_map(|p| {
            let text = std::fs::read_to_string(p).unwrap();
            let doc = Document::parse(&text).unwrap();
            let names = children(doc.root_element(), "interface").map(|i| name(i).to_owned());
            names.collect::<Vec<_>>()
        })
        .collect();
    for path in PROTOCOLS {
        println!("cargo::rerun-if-changed={path}");
        let text = std::fs::read_to_string(path).unwrap();
        let doc = Document::parse(&text).unwrap();
        for iface in children(doc.root_element(), "interface") {
            let iname = name(iface);
            let upper = iname.to_uppercase();
            let mut msgs = String::new();
            let mut count = 0;
            for req in children(iface, "request") {
                let (sig, types) = signature(req);
                let handler = HANDLERS
                    .iter()
                    .find(|h| (h.0, h.1) == (iname, name(req)))
                    .map_or("None".into(), |h| format!("Some({})", h.2));
                used += (handler != "None") as usize;
                let since = req.attribute("since").unwrap_or("1");
                let destructor = (req.attribute("type") == Some("destructor")) as u32;
                let n = types.len();
                let refs: String = types
                    .iter()
                    .map(|t| match t {
                        Some(t) if known.iter().any(|k| k == t) => {
                            format!("&{}, ", t.to_uppercase())
                        }
                        _ => "std::ptr::null(), ".into(),
                    })
                    .collect();
                writeln!(
                    msgs,
                    "MsgDesc {{ handler: {handler}, sig: c\"{sig}\".as_ptr().cast(), \
                     types: {{ static T: Types<{n}> = Types([{refs}]); T.0.as_ptr() }}, \
                     since: {since}, destructor: {destructor} }},"
                )
                .unwrap();
                count += 1;
            }
            let version = iface.attribute("version").unwrap();
            writeln!(
                out,
                "pub static {upper}: IfaceDesc = {{ static M: [MsgDesc; {count}] = [{msgs}];\n\
                 IfaceDesc {{ name: c\"{iname}\".as_ptr(), requests: M.as_ptr(), \
                 version: {version}, n_requests: {count} }} }};"
            )
            .unwrap();

            writeln!(events, "pub mod {iname} {{").unwrap();
            for (op, ev) in children(iface, "event").enumerate() {
                let (sig, _) = signature(ev);
                let ename = name(ev).to_uppercase();
                writeln!(
                    events,
                    "pub const {ename}: (u16, &std::ffi::CStr) = ({op}, c\"{sig}\");"
                )
                .unwrap();
            }
            events.push_str("}\n");
        }
    }
    assert_eq!(
        used,
        HANDLERS.len(),
        "HANDLERS has a name that the protocol does not define"
    );
    write!(
        out,
        "/// Olaylar: (opcode, imza).\npub mod ev {{\n{events}}}\n"
    )
    .unwrap();
    let dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    for shader in ["quad.vert", "quad.frag", "solid.frag", "shrink.frag"] {
        let path = format!("shaders/{shader}");
        println!("cargo::rerun-if-changed={path}");
        let status = std::process::Command::new("glslang")
            .args(["--quiet", "--target-env", "vulkan1.3", &path, "-o"])
            .arg(dir.join(format!("{shader}.spv")))
            .status()
            .expect("could not run glslang (inside nix develop?)");
        assert!(status.success(), "{path} derlenemedi");
    }
    std::fs::write(dir.join("proto.rs"), out).unwrap();
}
