import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // tableswitch with low=5, high=2 (high < low)
        byte[] bytes = ClassBuilder.of("BadTableSwitch").majorVersion(49)
            .withMethod(9, "bad", "(I)V", 1, 1, c -> c.iload(0).u1(0xAA).u1(0).u1(0).u4(14).u4(5).u4(2).returnVoid()).build();
        try {
            Class<?> cls = new MemoryLoader().define("BadTableSwitch", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.1.SWITCH_RANGE passed");
    }
}
