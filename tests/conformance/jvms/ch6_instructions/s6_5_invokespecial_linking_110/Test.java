import support.*;
public class Test {
    public static class Parent { public Parent(int x) {} }
    public static class Child extends Parent { public Child() { super(1); } }
    public static void main(String[] args) throws Throwable {
        // Call Child.<init>(I)V which only exists on Parent, not Child -> NoSuchMethodError!
        byte[] bytes = ClassBuilder.of("SpecCtorWrongOwner").withMethod(9, "run", "()Ljava/lang/Object;", 3, 0,
            c -> c.newObject("Test$Child").dup().iconst(1).invokespecial("Test$Child", "<init>", "(I)V").areturn()).build();
        try {
            new MemoryLoader().define("SpecCtorWrongOwner", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected NoSuchMethodError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoSuchMethodError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKESPECIAL.LINKING-110 passed");
    }
}
