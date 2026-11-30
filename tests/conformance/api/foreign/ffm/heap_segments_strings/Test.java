import java.lang.foreign.*;
public class Test {
    public static void main(String[] args) {
        int[] backing = {10, 20, 30};
        MemorySegment heap = MemorySegment.ofArray(backing);
        heap.setAtIndex(ValueLayout.JAVA_INT, 1, 99);
        if (backing[1] != 99) throw new AssertionError("heap view");
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment str = arena.allocateFrom("hello-ffm");
            if (!"hello-ffm".equals(str.getString(0))) throw new AssertionError("getString");
        }
        System.out.println("API.FOREIGN.HEAP_SEGMENTS_STRINGS passed");
    }
}
