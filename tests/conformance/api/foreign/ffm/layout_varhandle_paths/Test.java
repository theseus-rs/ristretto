import java.lang.foreign.*;
import java.lang.invoke.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Throwable {
        StructLayout point = MemoryLayout.structLayout(
            ValueLayout.JAVA_INT.withName("x"),
            ValueLayout.JAVA_INT.withName("y")
        );
        UnionLayout payload = MemoryLayout.unionLayout(
            ValueLayout.JAVA_LONG.withName("asLong"),
            point.withName("asPoint")
        );
        StructLayout packet = MemoryLayout.structLayout(
            ValueLayout.JAVA_BYTE.withName("tag"),
            MemoryLayout.paddingLayout(7),
            payload.withName("body")
        );
        SequenceLayout table = MemoryLayout.sequenceLayout(4, packet);

        Checks.assertEquals(packet.byteSize(), 16L, "packet size");
        Checks.assertEquals(packet.byteAlignment(), 8L, "packet alignment");
        long yOff = packet.byteOffset(
            MemoryLayout.PathElement.groupElement("body"),
            MemoryLayout.PathElement.groupElement("asPoint"),
            MemoryLayout.PathElement.groupElement("y")
        );
        Checks.assertEquals(yOff, 12L, "nested union/struct y offset");

        VarHandle tagVh = table.varHandle(
            MemoryLayout.PathElement.sequenceElement(),
            MemoryLayout.PathElement.groupElement("tag")
        );
        VarHandle xVh = table.varHandle(
            MemoryLayout.PathElement.sequenceElement(),
            MemoryLayout.PathElement.groupElement("body"),
            MemoryLayout.PathElement.groupElement("asPoint"),
            MemoryLayout.PathElement.groupElement("x")
        );
        VarHandle yVh = table.varHandle(
            MemoryLayout.PathElement.sequenceElement(),
            MemoryLayout.PathElement.groupElement("body"),
            MemoryLayout.PathElement.groupElement("asPoint"),
            MemoryLayout.PathElement.groupElement("y")
        );
        MethodHandle sliceH = table.sliceHandle(MemoryLayout.PathElement.sequenceElement());

        try (Arena arena = Arena.ofConfined()) {
            MemorySegment seg = arena.allocate(table);
            for (long i = 0; i < 4; i++) {
                tagVh.set(seg, 0L, i, (byte) (i + 1));
                xVh.set(seg, 0L, i, (int) (i * 10));
                yVh.set(seg, 0L, i, (int) (i * 100));
            }
            for (long i = 0; i < 4; i++) {
                Checks.assertEquals((byte) tagVh.get(seg, 0L, i), (byte) (i + 1), "tag " + i);
                Checks.assertEquals((int) xVh.get(seg, 0L, i), (int) (i * 10), "x " + i);
                Checks.assertEquals((int) yVh.get(seg, 0L, i), (int) (i * 100), "y " + i);
                MemorySegment elemSlice = (MemorySegment) sliceH.invokeExact(seg, 0L, i);
                Checks.assertEquals(elemSlice.byteSize(), 16L, "slice size " + i);
            }
        }
        System.out.println("API.FOREIGN.LAYOUT_VARHANDLE_PATHS passed");
    }
}
