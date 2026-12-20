import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.VarHandle;
import java.util.ArrayList;
import java.util.List;

public class Test {
    public static void main(String[] args) throws Throwable {
        // 1. Confined, shared, and auto arena lifecycle
        MemorySegment leaked;
        List<String> cleanups = new ArrayList<>();
        try (Arena confined = Arena.ofConfined()) {
            leaked = confined.allocate(32, 8);
            leaked.set(ValueLayout.JAVA_LONG, 0, 0x1122334455667788L);
            System.out.println("CONFINED_ALIVE:" + confined.scope().isAlive() + ":" + Long.toHexString(leaked.get(ValueLayout.JAVA_LONG, 0)));

            // Reinterpret cleanup actions run on arena close (LIFO)
            MemorySegment r1 = MemorySegment.ofAddress(0x1000L).reinterpret(16, confined, s -> cleanups.add("C1:" + s.byteSize()));
            MemorySegment r2 = MemorySegment.ofAddress(0x2000L).reinterpret(32, confined, s -> cleanups.add("C2:" + s.byteSize()));
            System.out.println("REINTERPRET_SIZES:" + r1.byteSize() + "," + r2.byteSize());

            // UTF-8 string roundtrip (JDK 21 preview API)
            MemorySegment utf = confined.allocateUtf8String("hello-jdk21-ffm");
            System.out.println("UTF8:" + utf.getUtf8String(0));
            utf.setUtf8String(0, "updated");
            System.out.println("UTF8_UPD:" + utf.getUtf8String(0));

            // StructLayout, UnionLayout, SequenceLayout, PaddingLayout, byteOffset, sliceHandle, varHandle
            UnionLayout numUnion = MemoryLayout.unionLayout(
                    ValueLayout.JAVA_LONG.withName("asLong"),
                    ValueLayout.JAVA_DOUBLE.withName("asDouble")
            );
            StructLayout recLayout = MemoryLayout.structLayout(
                    ValueLayout.JAVA_INT.withName("tag"),
                    MemoryLayout.paddingLayout(4),
                    numUnion.withName("val")
            );
            SequenceLayout seqLayout = MemoryLayout.sequenceLayout(3, recLayout);
            System.out.println("SIZES:" + numUnion.byteSize() + "," + recLayout.byteSize() + "," + seqLayout.byteSize());
            System.out.println("OFFSETS:"
                    + recLayout.byteOffset(MemoryLayout.PathElement.groupElement("tag")) + ","
                    + recLayout.byteOffset(MemoryLayout.PathElement.groupElement("val"), MemoryLayout.PathElement.groupElement("asDouble")));

            MemorySegment arrSeg = confined.allocate(seqLayout);
            VarHandle tagVh = seqLayout.varHandle(
                    MemoryLayout.PathElement.sequenceElement(),
                    MemoryLayout.PathElement.groupElement("tag"));
            VarHandle dblVh = seqLayout.varHandle(
                    MemoryLayout.PathElement.sequenceElement(),
                    MemoryLayout.PathElement.groupElement("val"),
                    MemoryLayout.PathElement.groupElement("asDouble"));
            VarHandle lngVh = seqLayout.varHandle(
                    MemoryLayout.PathElement.sequenceElement(),
                    MemoryLayout.PathElement.groupElement("val"),
                    MemoryLayout.PathElement.groupElement("asLong"));

            for (long i = 0; i < 3; i++) {
                tagVh.set(arrSeg, i, (int) (10 + i));
                dblVh.set(arrSeg, i, 1.5 * (i + 1));
            }
            System.out.println("VH_READ:" + tagVh.get(arrSeg, 2L) + ":" + dblVh.get(arrSeg, 1L)
                    + ":BITS_MATCH=" + ((long) lngVh.get(arrSeg, 1L) == Double.doubleToRawLongBits(3.0)));

            MethodHandle sliceHandle = seqLayout.sliceHandle(MemoryLayout.PathElement.sequenceElement());
            MemorySegment elem2 = (MemorySegment) sliceHandle.invokeExact(arrSeg, 2L);
            System.out.println("SLICE_ELEM2_TAG:" + elem2.get(ValueLayout.JAVA_INT, 0));

            // Bulk fill, copy, mismatch, readonly, heap array interop
            MemorySegment a = confined.allocate(16, 4);
            MemorySegment b = confined.allocate(16, 4);
            a.fill((byte) 0x2A);
            MemorySegment.copy(a, 0, b, 0, 16);
            System.out.println("MISMATCH_EQ:" + a.mismatch(b));
            b.set(ValueLayout.JAVA_BYTE, 11, (byte) 0x7F);
            System.out.println("MISMATCH_DIFF:" + a.mismatch(b));

            MemorySegment ro = a.asReadOnly();
            try {
                ro.set(ValueLayout.JAVA_BYTE, 0, (byte) 1);
                System.out.println("RO:UNEXPECTED_OK");
            } catch (UnsupportedOperationException e) {
                System.out.println("RO:UOE");
            }

            int[] heap = { 11, 22, 33, 44 };
            MemorySegment heapSeg = MemorySegment.ofArray(heap);
            SegmentAllocator slicer = SegmentAllocator.slicingAllocator(confined.allocate(32, 4));
            MemorySegment dst = slicer.allocate(16, 4);
            MemorySegment.copy(heapSeg, 0, dst, 0, 16);
            System.out.println("HEAP_COPY:" + dst.get(ValueLayout.JAVA_INT, 0) + "," + dst.get(ValueLayout.JAVA_INT, 12));
        }

        System.out.println("CLEANUPS:" + cleanups);
        try {
            leaked.get(ValueLayout.JAVA_LONG, 0);
            System.out.println("AFTER_CLOSE:UNEXPECTED_OK");
        } catch (IllegalStateException e) {
            System.out.println("AFTER_CLOSE:ISE");
        }

        // Shared and auto arenas
        try (Arena shared = Arena.ofShared()) {
            MemorySegment s = shared.allocate(8, 8);
            s.set(ValueLayout.JAVA_INT, 0, 98765);
            System.out.println("SHARED:" + s.get(ValueLayout.JAVA_INT, 0));
        }
        MemorySegment autoSeg = Arena.ofAuto().allocate(8, 8);
        autoSeg.set(ValueLayout.JAVA_LONG, 0, 555L);
        System.out.println("AUTO:" + autoSeg.get(ValueLayout.JAVA_LONG, 0));
    }
}
