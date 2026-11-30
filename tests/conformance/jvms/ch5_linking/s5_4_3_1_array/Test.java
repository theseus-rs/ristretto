import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        if (foreign.Visible.anchor() != 7) throw new AssertionError();
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        byte[] bytes = ClassBuilder.of("ArrayElemRef")
            .withMethod(flags, "missingArray", "()Ljava/lang/Object;", 1, 0,
                c -> c.iconst(1).anewarray("MissingArrayElementType").areturn())
            .withMethod(flags, "missingMulti", "()Ljava/lang/Object;", 2, 0,
                c -> c.iconst(1).iconst(1).multianewarray("[[LMissingArrayElementType;", 2).areturn())
            .withMethod(flags, "hiddenArray", "()Ljava/lang/Object;", 1, 0,
                c -> c.iconst(1).anewarray("foreign/PackageHidden").areturn())
            .build();
        Class<?> cls = new MemoryLoader().define("ArrayElemRef", bytes);
        for (String m : new String[]{"missingArray", "missingMulti"}) {
            try {
                cls.getMethod(m).invoke(null);
                throw new AssertionError(m + " succeeded");
            } catch (java.lang.reflect.InvocationTargetException e) {
                if (!(e.getCause() instanceof NoClassDefFoundError)) throw e.getCause();
            }
        }
        try {
            cls.getMethod("hiddenArray").invoke(null);
            throw new AssertionError("hiddenArray succeeded");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalAccessError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4.3.1.ARRAY passed");
    }
}
