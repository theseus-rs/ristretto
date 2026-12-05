use crate::sun::java2d::software::rasterizer::{
    ShapeSpanIteratorState, WIND_EVEN_ODD, WIND_NON_ZERO,
};
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Converts `ShapeSpanIteratorState` integer spans `[x0, y0, x1, y1]` into a JDK 8 Jules
/// `TrapezoidList` `int[]` (header `[count, left, top, right, bottom]` followed by 10 16.16
/// fixed-point ints per trapezoid).
fn spans_to_trapezoids(iter: &mut ShapeSpanIteratorState) -> Vec<i32> {
    iter.ensure_built();
    let count = iter.spans.len();
    let mut out = Vec::with_capacity(5 + count * 10);
    out.push(i32::try_from(count).unwrap_or(0));
    out.push(iter.bounds[0]);
    out.push(iter.bounds[1]);
    out.push(iter.bounds[2]);
    out.push(iter.bounds[3]);
    for &[x0, y0, x1, y1] in &iter.spans {
        let fx0 = x0.saturating_mul(65_536);
        let fy0 = y0.saturating_mul(65_536);
        let fx1 = x1.saturating_mul(65_536);
        let fy1 = y1.saturating_mul(65_536);
        // [top, bottom, left_p1x, left_p1y, left_p2x, left_p2y, right_p1x, right_p1y, right_p2x, right_p2y]
        out.extend_from_slice(&[fy0, fy1, fx0, fy0, fx0, fy1, fx1, fy0, fx1, fy1]);
    }
    out
}

fn feed_jules_ops(iter: &mut ShapeSpanIteratorState, points: &[i32], ops: &[i8], op_cnt: usize) {
    let mut pi = 0usize;
    let to_f32 = |fp: i32| -> f32 {
        #[expect(clippy::cast_precision_loss)]
        {
            fp as f32 / 256.0
        }
    };
    for &op in ops.iter().take(op_cnt) {
        match op {
            0 => {
                // MOVE_TO (2 points)
                if let (Some(&x), Some(&y)) = (points.get(pi), points.get(pi + 1)) {
                    iter.move_to(to_f32(x), to_f32(y));
                }
                pi += 2;
            }
            1 => {
                // LINE_TO (2 points)
                if let (Some(&x), Some(&y)) = (points.get(pi), points.get(pi + 1)) {
                    iter.line_to(to_f32(x), to_f32(y));
                }
                pi += 2;
            }
            2 => {
                // CURVE_TO (6 points)
                if let (Some(&x1), Some(&y1), Some(&x2), Some(&y2), Some(&x3), Some(&y3)) = (
                    points.get(pi),
                    points.get(pi + 1),
                    points.get(pi + 2),
                    points.get(pi + 3),
                    points.get(pi + 4),
                    points.get(pi + 5),
                ) {
                    iter.curve_to(
                        to_f32(x1),
                        to_f32(y1),
                        to_f32(x2),
                        to_f32(y2),
                        to_f32(x3),
                        to_f32(y3),
                    );
                }
                pi += 6;
            }
            3 => {
                // CLOSE_PATH
                iter.close_path();
            }
            _ => {}
        }
    }
    iter.path_done();
}

#[intrinsic_method(
    "sun/java2d/jules/JulesPathBuf.tesselateFillNative([I[BII[IIIIIII)[I",
    LessThanOrEqual(JAVA_8)
)]
pub fn tesselate_fill_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let clip_height = parameters.pop_int()?;
    let clip_width = parameters.pop_int()?;
    let clip_low_y = parameters.pop_int()?;
    let clip_low_x = parameters.pop_int()?;
    let winding_rule = parameters.pop_int()?;
    let _x_trap_array_length = parameters.pop_int()?;
    let _x_trap_array = parameters.pop()?;
    let op_cnt = parameters.pop_int()?;
    let _point_cnt = parameters.pop_int()?;
    let ops_val = parameters.pop()?;
    let point_array_val = parameters.pop()?;

    let vm = thread.vm()?;
    if point_array_val.is_null() || ops_val.is_null() || op_cnt <= 0 {
        let empty = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i32; 5]));
        return Ok(Some(empty));
    }

    let points: Vec<i32> = point_array_val.as_int_vec_ref()?.to_vec();
    let ops: Vec<i8> = ops_val.as_byte_vec_ref()?.to_vec();
    let mut iter = ShapeSpanIteratorState::default();
    iter.rule = if winding_rule == 1 {
        WIND_EVEN_ODD
    } else {
        WIND_NON_ZERO
    };
    if clip_width > 0 && clip_height > 0 {
        iter.set_clip_box(
            clip_low_x,
            clip_low_y,
            clip_low_x.saturating_add(clip_width),
            clip_low_y.saturating_add(clip_height),
        );
    }
    let count = usize::try_from(op_cnt).unwrap_or(0);
    feed_jules_ops(&mut iter, &points, &ops, count);

    let traps = spans_to_trapezoids(&mut iter);
    let arr = Value::new_object(vm.garbage_collector(), Reference::from(traps));
    Ok(Some(arr))
}

#[intrinsic_method(
    "sun/java2d/jules/JulesPathBuf.tesselateStrokeNative([I[BII[IIDIID[DIDDDDDDDIIII)[I",
    LessThanOrEqual(JAVA_8)
)]
pub fn tesselate_stroke_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let clip_height = parameters.pop_int()?;
    let clip_width = parameters.pop_int()?;
    let clip_low_y = parameters.pop_int()?;
    let clip_low_x = parameters.pop_int()?;
    let _m12 = parameters.pop_double()?;
    let _m11 = parameters.pop_double()?;
    let _m10 = parameters.pop_double()?;
    let _m02 = parameters.pop_double()?;
    let _m01 = parameters.pop_double()?;
    let _m00 = parameters.pop_double()?;
    let _offset = parameters.pop_double()?;
    let _dash_cnt = parameters.pop_int()?;
    let _dash_array = parameters.pop()?;
    let _miter_limit = parameters.pop_double()?;
    let _line_join = parameters.pop_int()?;
    let _line_cap = parameters.pop_int()?;
    let line_width = parameters.pop_double()?;
    let _x_trap_array_length = parameters.pop_int()?;
    let _x_trap_array = parameters.pop()?;
    let op_cnt = parameters.pop_int()?;
    let _point_cnt = parameters.pop_int()?;
    let ops_val = parameters.pop()?;
    let point_array_val = parameters.pop()?;

    let vm = thread.vm()?;
    if point_array_val.is_null() || ops_val.is_null() || op_cnt <= 0 {
        let empty = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i32; 5]));
        return Ok(Some(empty));
    }

    let points: Vec<i32> = point_array_val.as_int_vec_ref()?.to_vec();
    let ops: Vec<i8> = ops_val.as_byte_vec_ref()?.to_vec();
    #[expect(clippy::cast_possible_truncation)]
    let half_w = (line_width.max(1.0) * 0.5) as f32;

    // Expand each stroked segment into a quad outline and tessellate with NON_ZERO winding.
    let mut iter = ShapeSpanIteratorState::default();
    iter.rule = WIND_NON_ZERO;
    if clip_width > 0 && clip_height > 0 {
        iter.set_clip_box(
            clip_low_x,
            clip_low_y,
            clip_low_x.saturating_add(clip_width),
            clip_low_y.saturating_add(clip_height),
        );
    }

    let mut path_iter = ShapeSpanIteratorState::default();
    feed_jules_ops(
        &mut path_iter,
        &points,
        &ops,
        usize::try_from(op_cnt).unwrap_or(0),
    );
    for edge in &path_iter.edges {
        let dx = edge.x1 - edge.x0;
        let dy = edge.y1 - edge.y0;
        let len = dx.hypot(dy);
        if len < 1e-5 {
            continue;
        }
        let nx = (-dy / len) * half_w;
        let ny = (dx / len) * half_w;
        iter.move_to(edge.x0 + nx, edge.y0 + ny);
        iter.line_to(edge.x1 + nx, edge.y1 + ny);
        iter.line_to(edge.x1 - nx, edge.y1 - ny);
        iter.line_to(edge.x0 - nx, edge.y0 - ny);
        iter.close_path();
    }
    iter.path_done();

    let traps = spans_to_trapezoids(&mut iter);
    let arr = Value::new_object(vm.garbage_collector(), Reference::from(traps));
    Ok(Some(arr))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_tesselate_fill_native() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = tesselate_fill_native(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_tesselate_stroke_native() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = tesselate_stroke_native(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
                Value::Int(0),
                Value::Double(1.0),
                Value::Int(0),
                Value::Int(0),
                Value::Double(10.0),
                Value::Object(None),
                Value::Int(0),
                Value::Double(0.0),
                Value::Double(1.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Double(1.0),
                Value::Double(0.0),
                Value::Double(0.0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert!(result.is_some());
        Ok(())
    }
}
