public class Test {
    static Class<?> callee() {
        return StackWalker.getInstance(StackWalker.Option.RETAIN_CLASS_REFERENCE).getCallerClass();
    }
    public static void main(String[] args) {
        if (callee() != Test.class) throw new AssertionError("caller class");
        long depth = StackWalker.getInstance().walk(s -> s.count());
        if (depth < 1) throw new AssertionError("depth=" + depth);
        System.out.println("API.LANG.STACK_WALKER passed");
    }
}
