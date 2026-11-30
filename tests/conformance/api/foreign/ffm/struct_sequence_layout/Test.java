import java.lang.foreign.*;
import java.lang.invoke.VarHandle;
public class Test {
    public static void main(String[] args) {
        StructLayout pt = MemoryLayout.structLayout(
            ValueLayout.JAVA_INT.withName("x"),
            ValueLayout.JAVA_INT.withName("y")
        );
        SequenceLayout seq = MemoryLayout.sequenceLayout(3, pt);
        VarHandle xh = seq.varHandle(MemoryLayout.PathElement.sequenceElement(), MemoryLayout.PathElement.groupElement("x"));
        VarHandle yh = seq.varHandle(MemoryLayout.PathElement.sequenceElement(), MemoryLayout.PathElement.groupElement("y"));
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment seg = arena.allocate(seq);
            for (long i = 0; i < 3; i++) {
                xh.set(seg, 0L, i, (int) (i * 10));
                yh.set(seg, 0L, i, (int) (i * 10 + 1));
            }
            if ((int) xh.get(seg, 0L, 2L) != 20 || (int) yh.get(seg, 0L, 2L) != 21) throw new AssertionError("struct seq");
        }
        System.out.println("API.FOREIGN.STRUCT_SEQUENCE_LAYOUT passed");
    }
}
