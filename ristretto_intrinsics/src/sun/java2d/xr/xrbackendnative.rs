pub(crate) mod java8;
#[cfg(target_os = "linux")]
pub(crate) mod linux;

pub use java8::{
    copy_area, create_gc, create_picture_native, create_pixmap, free_gc, free_picture, free_pixmap,
    gc_rectangles_native, init_ids, pad_blit_native, put_mask_native, render_composite,
    render_composite_trapezoids_native, render_rectangle, set_filter, set_gc_exposures,
    set_gc_foreground, set_gc_mode, set_picture_repeat, x_render_composite_text_native,
    x_render_create_glyph_set_native, x_render_rectangles_native, xr_add_glyphs_native,
    xr_create_linear_gradient_paint_native, xr_create_radial_gradient_paint_native,
    xr_free_glyphs_native, xr_set_clip_native, xr_set_transform_native,
};
#[cfg(target_os = "linux")]
pub use linux::{
    copy_area_linux_ge_v11, create_gc_linux_ge_v11, create_picture_native_linux_ge_v11,
    create_pixmap_linux_ge_v11, free_gc_linux_ge_v11, free_picture_linux_ge_v11,
    free_pixmap_linux_ge_v11, gcrectangles_native_linux_ge_v11, init_ids_linux_ge_v11,
    pad_blit_native_linux_ge_v11, put_mask_native_linux_ge_v11, render_composite_linux_ge_v11,
    render_rectangle_linux_ge_v11, set_filter_linux_ge_v11, set_gcexposures_linux_ge_v11,
    set_gcforeground_linux_ge_v11, set_gcmode_linux_ge_v11, set_picture_repeat_linux_ge_v11,
    xradd_glyphs_native_linux_ge_v11, xrcreate_linear_gradient_paint_native_linux_ge_v11,
    xrcreate_radial_gradient_paint_native_linux_ge_v11, xrender_composite_text_native_linux_ge_v11,
    xrender_create_glyph_set_native_linux_ge_v11, xrender_rectangles_native_linux_ge_v11,
    xrfree_glyphs_native_linux_ge_v11, xrset_clip_native_linux_ge_v11,
    xrset_transform_native_linux_ge_v11,
};
