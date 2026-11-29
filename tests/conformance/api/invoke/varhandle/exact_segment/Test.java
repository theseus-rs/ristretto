import java.lang.foreign.Arena;
import java.lang.foreign.MemorySegment;
import java.lang.foreign.ValueLayout;
import java.lang.invoke.VarHandle;

public class Test {
    public static void main(String[] args) {
        try (Arena arena = Arena.ofConfined()) {
            VarHandle handle = ValueLayout.JAVA_DOUBLE.varHandle().withInvokeExactBehavior();
            MemorySegment memory = arena.allocate(ValueLayout.JAVA_DOUBLE);
            handle.set(memory, 0L, 2.75);
            try {
                handle.set(memory, 0L, 3.0f);
                throw new AssertionError("accepted float operand");
            } catch (java.lang.invoke.WrongMethodTypeException expected) {}
            if ((double) handle.get(memory, 0L) != 2.75 || memory.get(ValueLayout.JAVA_DOUBLE, 0) != 2.75) {
                throw new AssertionError("exact segment storage");
            }
        }
        System.out.println("Exact segment descriptor passed");
    }
}
