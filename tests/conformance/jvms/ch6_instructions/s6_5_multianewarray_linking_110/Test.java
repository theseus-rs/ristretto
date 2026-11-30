import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        if (foreign.Visible.anchor() != 7) throw new AssertionError();
        byte[] bytes = ClassBuilder.of("MultiInacc").withMethod(9, "run", "()Ljava/lang/Object;", 2, 0,
            c -> c.iconst(1).iconst(1).multianewarray("[[Lforeign/PackageHidden;", 2).areturn()).build();
        try {
            new MemoryLoader().define("MultiInacc", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected IllegalAccessError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalAccessError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.MULTIANEWARRAY.LINKING-110 passed");
    }
}
