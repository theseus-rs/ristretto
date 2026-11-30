import java.lang.foreign.*;
public class Test {
    public static void main(String[] args) {
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment seg = arena.allocate(16, 8);
            MemorySegment ro = seg.asSlice(4, 8).asReadOnly();
            try { ro.set(ValueLayout.JAVA_INT, 0, 1); throw new AssertionError("ro write"); }
            catch (IllegalArgumentException expected) {}
            try { seg.get(ValueLayout.JAVA_INT, 14); throw new AssertionError("oob"); }
            catch (IndexOutOfBoundsException expected) {}
            try { seg.get(ValueLayout.JAVA_INT, 1); throw new AssertionError("unaligned"); }
            catch (IllegalArgumentException expected) {}
            seg.set(ValueLayout.JAVA_INT_UNALIGNED, 1, 123);
            if (seg.get(ValueLayout.JAVA_INT_UNALIGNED, 1) != 123) throw new AssertionError("unaligned ok");
        }
        System.out.println("API.FOREIGN.SLICES_BOUNDS_ALIGNMENT passed");
    }
}
