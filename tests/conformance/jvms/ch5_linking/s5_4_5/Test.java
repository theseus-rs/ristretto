import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] baseBytes = ClassBuilder.of("p1/Base")
            .withDefaultConstructor()
            .withMethod(0, "m", "()I", 1, 1, c -> c.bipush(1).ireturn())
            .withMethod(ClassBuilder.ACC_PUBLIC, "callM", "()I", 1, 1,
                c -> c.aload(0).invokevirtual("p1/Base", "m", "()I").ireturn())
            .build();
        byte[] subBytes = ClassBuilder.of("p2/Sub")
            .superClass("p1/Base")
            .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 1, 1,
                c -> c.aload(0).invokespecial("p1/Base", "<init>", "()V").returnVoid())
            .withMethod(ClassBuilder.ACC_PUBLIC, "m", "()I", 1, 1, c -> c.bipush(2).ireturn())
            .build();
        MemoryLoader loader = new MemoryLoader();
        loader.put("p1.Base", baseBytes).put("p2.Sub", subBytes);
        Object sub = loader.loadClass("p2.Sub").getConstructor().newInstance();
        int res = (Integer) loader.loadClass("p1.Base").getMethod("callM").invoke(sub);
        if (res != 1) throw new AssertionError("cross-package package-private overridden: " + res);
        System.out.println("JVMS.5.4.5 passed");
    }
}
