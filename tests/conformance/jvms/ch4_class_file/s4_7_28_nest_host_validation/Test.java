import java.lang.reflect.InvocationTargetException;
import support.*;

public class Test {
    public static void main(String[] args) throws Throwable {
        // Define ValidHost and FakeMember in the SAME loader/package;
        // ValidHost does NOT list FakeMember in NestMembers.
        byte[] validHost = ClassBuilder.of("ValidHost")
            .majorVersion(55)
            .withMethod(ClassBuilder.ACC_PRIVATE | ClassBuilder.ACC_STATIC, "secret", "()I", 1, 0,
                c -> c.bipush(99).ireturn())
            .build();
        byte[] fakeMember = ClassBuilder.of("FakeMember")
            .majorVersion(55)
            .withNestHost("ValidHost")
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "steal", "()I", 2, 0,
                c -> c.invokestatic("ValidHost", "secret", "()I").ireturn())
            .build();

        MemoryLoader loader = new MemoryLoader();
        Class<?> hostCls = loader.define("ValidHost", validHost);
        Class<?> cls = loader.define("FakeMember", fakeMember);
        try {
            cls.getMethod("steal").invoke(null);
            throw new AssertionError("mismatched NestHost should have failed with LinkageError");
        } catch (InvocationTargetException e) {
            Throwable cause = e.getCause();
            // JDK 11 throws IncompatibleClassChangeError; JDK 17+ throws IllegalAccessError (both LinkageError).
            if (!(cause instanceof IllegalAccessError) && !(cause instanceof IncompatibleClassChangeError)) {
                throw new AssertionError("expected IllegalAccessError or IncompatibleClassChangeError, got " + cause);
            }
        }
        Checks.assertEquals(cls.getNestHost(), cls, "invalid NestHost falls back to self per JVMS 5.4.4 / Class.getNestHost");
        Checks.assertFalse(cls.isNestmateOf(hostCls), "FakeMember must not be nestmate of ValidHost");
        System.out.println("JVMS.4.7.28.NEST_HOST_VALIDATION passed");
    }
}
