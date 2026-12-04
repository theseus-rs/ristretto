import java.lang.foreign.*;
import java.lang.invoke.MethodType;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        FunctionDescriptor fd = FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.JAVA_LONG)
            .appendArgumentLayouts(ValueLayout.ADDRESS)
            .changeReturnLayout(ValueLayout.JAVA_DOUBLE);
        Checks.assertEquals(fd.argumentLayouts().size(), 2, "2 args");
        Checks.assertEquals(fd.toMethodType(), MethodType.methodType(double.class, long.class, MemorySegment.class), "toMethodType");

        FunctionDescriptor voidFd = fd.dropReturnLayout();
        Checks.assertTrue(voidFd.returnLayout().isEmpty(), "dropReturnLayout empty");
        Checks.assertEquals(voidFd.toMethodType(), MethodType.methodType(void.class, long.class, MemorySegment.class), "void MethodType");

        // MemorySegment.NULL & ofAddress
        Checks.assertEquals(MemorySegment.NULL.address(), 0L, "NULL address 0");
        Checks.assertEquals(MemorySegment.NULL.byteSize(), 0L, "NULL size 0");
        Checks.assertEquals(MemorySegment.ofAddress(0x1000L).address(), 0x1000L, "ofAddress");

        // MemorySegment.elements() sequential and parallel streams
        try (Arena arena = Arena.ofShared()) {
            MemorySegment arr = arena.allocateFrom(ValueLayout.JAVA_INT, 1, 2, 3, 4, 5, 6, 7, 8);
            int seqSum = arr.elements(ValueLayout.JAVA_INT)
                .mapToInt(s -> s.get(ValueLayout.JAVA_INT, 0))
                .sum();
            int parSum = arr.elements(ValueLayout.JAVA_INT)
                .parallel()
                .mapToInt(s -> s.get(ValueLayout.JAVA_INT, 0))
                .sum();
            Checks.assertEquals(seqSum, 36, "elements() sequential sum");
            Checks.assertEquals(parSum, 36, "elements() parallel sum");
        }
        System.out.println("API.FOREIGN.FUNCTION_DESC_AND_STREAMS passed");
    }
}
