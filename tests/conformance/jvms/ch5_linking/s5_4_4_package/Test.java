import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        if (pkg.Peer.class.getName().isEmpty()) throw new AssertionError();
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        byte[] callerBytes = ClassBuilder.of("pkg/Caller")
            .withMethod(flags, "readField", "()I", 1, 0, c -> c.getstatic("pkg/Peer", "packageField", "I").ireturn())
            .withMethod(flags, "callMethod", "()I", 1, 0, c -> c.invokestatic("pkg/Peer", "packageMethod", "()I").ireturn())
            .build();
        Class<?> caller = new MemoryLoader().define("pkg.Caller", callerBytes);
        for (String m : new String[]{"readField", "callMethod"}) {
            try {
                caller.getMethod(m).invoke(null);
                throw new AssertionError("cross-loader package access succeeded: " + m);
            } catch (java.lang.reflect.InvocationTargetException e) {
                if (!(e.getCause() instanceof IllegalAccessError)) throw e.getCause();
            }
        }
        System.out.println("JVMS.5.4.4.PACKAGE passed");
    }
}
