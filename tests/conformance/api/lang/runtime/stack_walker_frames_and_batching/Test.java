import java.util.List;
import java.util.stream.Collectors;

public class Test {
    static final class CallerHelper {
        static Class<?> getCaller() {
            return StackWalker.getInstance(StackWalker.Option.RETAIN_CLASS_REFERENCE).getCallerClass();
        }
    }

    static List<String> walkAtBottom() {
        StackWalker walker = StackWalker.getInstance(StackWalker.Option.RETAIN_CLASS_REFERENCE);
        return walker.walk(stream -> stream
                .map(frame -> frame.getClassName() + "#" + frame.getMethodName())
                .collect(Collectors.toList()));
    }

    static List<String> recurse(int remaining) {
        if (remaining == 0) {
            return walkAtBottom();
        }
        return recurse(remaining - 1);
    }

    public static void main(String[] args) {
        Class<?> caller = CallerHelper.getCaller();
        if (caller != Test.class) {
            throw new AssertionError("expected caller Test, got: " + caller);
        }

        int depth = 24;
        List<String> frames = recurse(depth);
        if (frames.isEmpty()) {
            throw new AssertionError("empty stack walk");
        }
        String first = frames.get(0);
        if (!"Test#walkAtBottom".equals(first)) {
            throw new AssertionError("expected top frame Test#walkAtBottom, got: " + first);
        }
        for (String frame : frames) {
            if (frame.startsWith("java.lang.StackWalker#")
                    || frame.startsWith("java.lang.StackStreamFactory")) {
                throw new AssertionError("internal StackWalker frame leaked: " + frame);
            }
        }
        long recurseCount = frames.stream().filter("Test#recurse"::equals).count();
        if (recurseCount != depth + 1) {
            throw new AssertionError("expected " + (depth + 1) + " recurse frames, got " + recurseCount
                    + " (total frames=" + frames.size() + ")");
        }
        if (!frames.contains("Test#main")) {
            throw new AssertionError("missing Test#main in walked frames: " + frames);
        }
        System.out.println("API.LANG.STACK_WALKER_FRAMES_AND_BATCHING passed");
    }
}
