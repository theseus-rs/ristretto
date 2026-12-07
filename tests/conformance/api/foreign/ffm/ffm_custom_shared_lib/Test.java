import java.lang.foreign.Arena;
import java.lang.foreign.FunctionDescriptor;
import java.lang.foreign.Linker;
import java.lang.foreign.MemoryLayout;
import java.lang.foreign.MemorySegment;
import java.lang.foreign.StructLayout;
import java.lang.foreign.SymbolLookup;
import java.lang.foreign.ValueLayout;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.nio.file.Path;

public class Test {
    static int mulCallback(int a, int b) {
        return a * b;
    }

    public static void main(String[] args) throws Throwable {
        String libDir = System.getProperty("java.library.path");
        Path libPath = Path.of(libDir, System.mapLibraryName("ffm_helper"));
        Linker linker = Linker.nativeLinker();

        StructLayout pairLayout = MemoryLayout.structLayout(
                ValueLayout.JAVA_INT.withName("x"),
                ValueLayout.JAVA_INT.withName("y")
        );

        try (Arena arena = Arena.ofConfined()) {
            SymbolLookup lookup = SymbolLookup.libraryLookup(libPath, arena);

            MethodHandle add = linker.downcallHandle(
                    lookup.find("ffm_add_i32").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.JAVA_INT, ValueLayout.JAVA_INT));
            System.out.println("ADD:" + (int) add.invokeExact(19, 23));

            MethodHandle sumPair = linker.downcallHandle(
                    lookup.find("ffm_sum_pair").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_LONG, pairLayout));
            MemorySegment pIn = arena.allocate(pairLayout);
            pIn.set(ValueLayout.JAVA_INT, 0, 7);
            pIn.set(ValueLayout.JAVA_INT, 4, 35);
            System.out.println("SUM_PAIR:" + (long) sumPair.invokeExact(pIn));

            MethodHandle makePair = linker.downcallHandle(
                    lookup.find("ffm_make_pair").orElseThrow(),
                    FunctionDescriptor.of(pairLayout, ValueLayout.JAVA_INT, ValueLayout.JAVA_INT));
            MemorySegment pOut = (MemorySegment) makePair.invokeExact((java.lang.foreign.SegmentAllocator) arena, 10, 21);
            System.out.println("MAKE_PAIR:" + pOut.get(ValueLayout.JAVA_INT, 0) + "," + pOut.get(ValueLayout.JAVA_INT, 4));

            MethodHandle cbTarget = MethodHandles.lookup().findStatic(
                    Test.class, "mulCallback", MethodType.methodType(int.class, int.class, int.class));
            MemorySegment stub = linker.upcallStub(
                    cbTarget,
                    FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.JAVA_INT, ValueLayout.JAVA_INT),
                    arena);
            MethodHandle applyCb = linker.downcallHandle(
                    lookup.find("ffm_apply_cb").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.ADDRESS, ValueLayout.JAVA_INT, ValueLayout.JAVA_INT));
            System.out.println("UPCALL:" + (int) applyCb.invokeExact(stub, 6, 7));

            MethodHandle strLen = linker.downcallHandle(
                    lookup.find("ffm_str_len").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.ADDRESS));
            MemorySegment cstr = arena.allocateFrom("native-ffm");
            System.out.println("STRLEN:" + (int) strLen.invokeExact(cstr));
        }
    }
}
