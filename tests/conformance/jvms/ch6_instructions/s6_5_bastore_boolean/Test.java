import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("BastoreBool")
            .withMethod(9, "store", "([ZI)Z", 3, 2, c -> c.aload(0).iconst(0).iload(1).bastore().aload(0).iconst(0).baload().ireturn());
        Class<?> cls = new MemoryLoader().define("BastoreBool", cb.build());
        boolean[] arr = new boolean[1];
        if ((Boolean) cls.getMethod("store", boolean[].class, int.class).invoke(null, arr, 2)) throw new AssertionError("2 -> false");
        if (!(Boolean) cls.getMethod("store", boolean[].class, int.class).invoke(null, arr, 3)) throw new AssertionError("3 -> true");
        System.out.println("JVMS.6.5.BASTORE.BOOLEAN passed");
    }
}
