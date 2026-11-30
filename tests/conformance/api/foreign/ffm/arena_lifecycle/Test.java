import java.lang.foreign.*;
public class Test {
    public static void main(String[] args) {
        MemorySegment leaked;
        try (Arena arena = Arena.ofConfined()) {
            leaked = arena.allocate(16);
            if (!leaked.scope().isAlive()) throw new AssertionError("alive");
            leaked.set(ValueLayout.JAVA_INT, 0, 42);
            if (leaked.get(ValueLayout.JAVA_INT, 0) != 42) throw new AssertionError("read");
        }
        if (leaked.scope().isAlive()) throw new AssertionError("closed");
        try { leaked.get(ValueLayout.JAVA_INT, 0); throw new AssertionError("use-after-close"); }
        catch (IllegalStateException expected) {}
        try (Arena shared = Arena.ofShared()) {
            MemorySegment s = shared.allocate(8);
            s.set(ValueLayout.JAVA_LONG, 0, 99L);
            if (s.get(ValueLayout.JAVA_LONG, 0) != 99L) throw new AssertionError("shared");
        }
        System.out.println("API.FOREIGN.ARENA_LIFECYCLE passed");
    }
}
