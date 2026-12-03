import support.*;

public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("IsoCounter")
            .withDefaultConstructor()
            .withField(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "count", "I")
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "inc", "()I", 2, 0,
                c -> c.getstatic("IsoCounter", "count", "I")
                      .iconst(1)
                      .iadd()
                      .dup()
                      .putstatic("IsoCounter", "count", "I")
                      .ireturn())
            .build();

        MemoryLoader l1 = new MemoryLoader();
        MemoryLoader l2 = new MemoryLoader();
        Class<?> c1 = l1.define("IsoCounter", bytes);
        Class<?> c2 = l2.define("IsoCounter", bytes);

        Checks.assertTrue(c1 != c2, "distinct loaders must define distinct Class objects");
        Checks.assertFalse(c1.equals(c2), "equals false across sibling loaders");
        Checks.assertEquals(((Integer) c1.getMethod("inc").invoke(null)).intValue(), 1, "c1 first inc");
        Checks.assertEquals(((Integer) c1.getMethod("inc").invoke(null)).intValue(), 2, "c1 second inc");
        Checks.assertEquals(((Integer) c2.getMethod("inc").invoke(null)).intValue(), 1, "c2 static field isolated");

        Object o1 = c1.getDeclaredConstructor().newInstance();
        Checks.assertTrue(c1.isInstance(o1), "c1.isInstance(o1)");
        Checks.assertFalse(c2.isInstance(o1), "c2 must not consider c1 instance assignable");
        Checks.assertThrows(ClassCastException.class, () -> c2.cast(o1), "cross-loader cast must throw CCE");

        System.out.println("JLS.12.2.CLASS_LOADING_IDENTITY passed");
    }
}
