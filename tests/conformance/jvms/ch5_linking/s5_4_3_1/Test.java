import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        if (foreign.Visible.anchor() != 7) throw new AssertionError();
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        byte[] bytes = ClassBuilder.of("InaccessibleRef")
            .withMethod(flags, "loadClass", "()Ljava/lang/Class;", 1, 0,
                c -> c.ldcClass("foreign/PackageHidden").areturn())
            .withMethod(flags, "newInstance", "()Ljava/lang/Object;", 2, 0,
                c -> c.newObject("foreign/PackageHidden").pop().aconstNull().areturn())
            .build();
        Class<?> cls = new MemoryLoader().define("InaccessibleRef", bytes);
        for (String m : new String[]{"loadClass", "newInstance"}) {
            try {
                cls.getMethod(m).invoke(null);
                throw new AssertionError(m + " succeeded");
            } catch (java.lang.reflect.InvocationTargetException e) {
                if (!(e.getCause() instanceof IllegalAccessError)) throw e.getCause();
            }
        }
        System.out.println("JVMS.5.4.3.1 passed");
    }
}
