import java.lang.foreign.*;
import java.nio.ByteOrder;
public class Test {
    public static void main(String[] args) {
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment a = arena.allocate(16);
            MemorySegment b = arena.allocate(16);
            ValueLayout.OfInt beInt = ValueLayout.JAVA_INT_UNALIGNED.withOrder(ByteOrder.BIG_ENDIAN);
            a.set(beInt, 0, 0x01020304);
            if (a.get(ValueLayout.JAVA_BYTE, 0) != 1 || a.get(ValueLayout.JAVA_BYTE, 3) != 4) throw new AssertionError("endian");
            b.copyFrom(a);
            if (a.mismatch(b) != -1L) throw new AssertionError("copy/mismatch");
            b.set(ValueLayout.JAVA_BYTE, 5, (byte) 9);
            if (a.mismatch(b) != 5L) throw new AssertionError("mismatch offset");
        }
        System.out.println("API.FOREIGN.MEMORY_SEGMENT_ACCESS passed");
    }
}
