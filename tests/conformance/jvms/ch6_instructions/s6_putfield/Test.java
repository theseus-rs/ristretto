import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpPUTFIELD");
        cb.withDefaultConstructor().withField(ClassBuilder.ACC_PUBLIC, "f", "I").withMethod(9, "run", "()I", 3, 1, c -> c.newObject("OpPUTFIELD").dup().invokespecial("OpPUTFIELD", "<init>", "()V").astore(0).aload(0).bipush(62).putfield("OpPUTFIELD", "f", "I").aload(0).getfield("OpPUTFIELD", "f", "I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpPUTFIELD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 62) throw new AssertionError("JVMS.6.PUTFIELD expected 62, got " + res);
        System.out.println("JVMS.6.PUTFIELD passed");
    }
}
