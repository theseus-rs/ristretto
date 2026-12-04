import java.lang.invoke.*;
import support.*;

public class Test {
    private static int hostSecret() {
        return 777;
    }

    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("HiddenHelper")
            .majorVersion(61)
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "readHostSecret", "()I", 2, 0,
                c -> c.invokestatic("Test", "hostSecret", "()I").ireturn())
            .build();

        MethodHandles.Lookup lookup = MethodHandles.lookup();
        MethodHandles.Lookup hiddenLookup = lookup.defineHiddenClass(
            bytes, true, MethodHandles.Lookup.ClassOption.NESTMATE, MethodHandles.Lookup.ClassOption.STRONG);
        Class<?> hidden = hiddenLookup.lookupClass();

        Checks.assertTrue(hidden.isHidden(), "isHidden()");
        Checks.assertEquals(hidden.getNestHost(), Test.class, "hidden nestmate host is Test");
        Checks.assertTrue(hidden.isNestmateOf(Test.class), "isNestmateOf host");
        Checks.assertTrue(hidden.getCanonicalName() == null, "hidden class has null canonical name");

        MethodHandle mh = hiddenLookup.findStatic(hidden, "readHostSecret", MethodType.methodType(int.class));
        Checks.assertEquals((int) mh.invokeExact(), 777, "hidden nestmate accessed private static hostSecret()");

        Checks.assertThrows(ClassNotFoundException.class,
            () -> Class.forName(hidden.getName()),
            "hidden class not discoverable via Class.forName");

        System.out.println("API.INVOKE.HIDDEN_CLASSES passed");
    }
}
