import java.lang.foreign.*;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment slab = arena.allocate(128, 8);
            SegmentAllocator slicer = SegmentAllocator.slicingAllocator(slab);
            MemorySegment s1 = slicer.allocate(16, 8);
            MemorySegment s2 = slicer.allocate(16, 8);
            Checks.assertEquals(s2.address() - s1.address(), 16L, "slicingAllocator contiguous");

            s1.fill((byte) 0x5A);
            MemorySegment.copy(s1, 0, s2, 0, 16);
            Checks.assertEquals(s1.mismatch(s2), -1L, "identical after copy");
            s2.set(ValueLayout.JAVA_BYTE, 7, (byte) 0x00);
            Checks.assertEquals(s1.mismatch(s2), 7L, "mismatch at offset 7");

            // ByteBuffer interop
            ByteBuffer bb = s1.asByteBuffer().order(ByteOrder.LITTLE_ENDIAN);
            bb.putInt(0, 0x01020304);
            Checks.assertEquals(s1.get(ValueLayout.JAVA_INT_UNALIGNED.withOrder(ByteOrder.LITTLE_ENDIAN), 0), 0x01020304, "asByteBuffer write visible");

            ByteBuffer heapBuf = ByteBuffer.allocate(8).order(ByteOrder.BIG_ENDIAN);
            heapBuf.putLong(0, 0x1122334455667788L);
            MemorySegment fromBuf = MemorySegment.ofBuffer(heapBuf);
            Checks.assertEquals(fromBuf.get(ValueLayout.JAVA_LONG_UNALIGNED.withOrder(ByteOrder.BIG_ENDIAN), 0), 0x1122334455667788L, "ofBuffer read");
        }
        System.out.println("API.FOREIGN.SEGMENT_ALLOCATOR_AND_BULK passed");
    }
}
