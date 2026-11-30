import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("BoolIreturn")
            .withMethod(9, "fromInt", "(I)Z", 1, 1, c -> c.iload(0).ireturn());
        Class<?> cls = new MemoryLoader().define("BoolIreturn", cb.build());
        if ((Boolean) cls.getMethod("fromInt", int.class).invoke(null, 2)) throw new AssertionError("2 -> false");
        if (!(Boolean) cls.getMethod("fromInt", int.class).invoke(null, 3)) throw new AssertionError("3 -> true");
        System.out.println("JVMS.6.5.IRETURN.BOOLEAN passed");
    }
}
