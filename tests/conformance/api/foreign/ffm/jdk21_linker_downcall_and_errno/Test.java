import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.VarHandle;
import java.nio.file.Path;

public class Test {
    public static void main(String[] args) throws Throwable {
        String libDir = System.getProperty("java.library.path");
        Path libPath = Path.of(libDir, System.mapLibraryName("ffm21_abi"));
        Linker linker = Linker.nativeLinker();

        try (Arena arena = Arena.ofConfined()) {
            SymbolLookup lib = SymbolLookup.libraryLookup(libPath, arena);

            MethodHandle add = linker.downcallHandle(
                    lib.find("ffm21_add_i32").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.JAVA_INT, ValueLayout.JAVA_INT),
                    Linker.Option.isTrivial());
            System.out.println("ADD_TRIVIAL:" + (int) add.invokeExact(100, -58));

            MethodHandle mix = linker.downcallHandle(
                    lib.find("ffm21_mix_i64").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_LONG, ValueLayout.JAVA_INT, ValueLayout.JAVA_LONG, ValueLayout.JAVA_INT));
            System.out.println("MIX:" + (long) mix.invokeExact(12, 500_000_000_000L, 34));

            MethodHandle fma = linker.downcallHandle(
                    lib.find("ffm21_fma_f64").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_DOUBLE, ValueLayout.JAVA_DOUBLE, ValueLayout.JAVA_DOUBLE, ValueLayout.JAVA_DOUBLE));
            System.out.println("FMA:" + (double) fma.invokeExact(2.5, 4.0, 0.75));

            MethodHandle cstrSum = linker.downcallHandle(
                    lib.find("ffm21_cstr_sum").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.ADDRESS));
            MemorySegment str = arena.allocateUtf8String("ABC");
            System.out.println("CSTR_SUM:" + (int) cstrSum.invokeExact(str));

            // captureCallState("errno") via stdlib strtoll overflow
            SymbolLookup stdlib = linker.defaultLookup();
            StructLayout stateLayout = Linker.Option.captureStateLayout();
            VarHandle errnoVh = stateLayout.varHandle(MemoryLayout.PathElement.groupElement("errno"));
            MethodHandle strtoll = linker.downcallHandle(
                    stdlib.find("strtoll").orElseThrow(),
                    FunctionDescriptor.of(
                            ValueLayout.JAVA_LONG,
                            ValueLayout.ADDRESS,
                            ValueLayout.ADDRESS,
                            ValueLayout.JAVA_INT),
                    Linker.Option.captureCallState("errno"));

            MemorySegment state = arena.allocate(stateLayout);
            MemorySegment ok = arena.allocateUtf8String("9876543210");
            long okVal = (long) strtoll.invokeExact(state, ok, MemorySegment.NULL, 10);
            System.out.println("STRTOLL_OK:" + okVal);

            MemorySegment ovf = arena.allocateUtf8String("999999999999999999999999999999999999999");
            long ovfVal = (long) strtoll.invokeExact(state, ovf, MemorySegment.NULL, 10);
            int err = (int) errnoVh.get(state);
            System.out.println("STRTOLL_OVF:" + (ovfVal == Long.MAX_VALUE) + ":ERRNO_NONZERO=" + (err != 0));
        }
    }
}
