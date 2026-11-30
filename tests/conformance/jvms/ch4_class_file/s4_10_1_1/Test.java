import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        // Two distinct class loaders each define their own class "DupType"; verification distinguishes them via defining loader.
        byte[] t1 = ClassBuilder.of("DupType").withDefaultConstructor().build();
        byte[] use1 = ClassBuilder.of("UseDup")
            .withMethod(9, "make", "()LDupType;", 2, 0,
                c -> c.newObject("DupType").dup().invokespecial("DupType", "<init>", "()V").areturn()).build();
        MemoryLoader l1 = new MemoryLoader().put("DupType", t1).put("UseDup", use1);
        MemoryLoader l2 = new MemoryLoader().put("DupType", t1).put("UseDup", use1);
        Object o1 = l1.loadClass("UseDup").getMethod("make").invoke(null);
        Object o2 = l2.loadClass("UseDup").getMethod("make").invoke(null);
        if (o1.getClass() == o2.getClass() || o1.getClass().getClassLoader() != l1 || o2.getClass().getClassLoader() != l2) {
            throw new AssertionError("loader identity mismatch");
        }
        System.out.println("JVMS.4.10.1.1 passed");
    }
}
