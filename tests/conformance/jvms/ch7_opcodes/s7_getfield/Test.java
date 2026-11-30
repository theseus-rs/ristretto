import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpGETFIELD");
        cb.withDefaultConstructor().withField(ClassBuilder.ACC_PUBLIC, "f", "I").withMethod(9, "run", "()I", 3, 1, c -> c.newObject("OpGETFIELD").dup().invokespecial("OpGETFIELD", "<init>", "()V").astore(0).aload(0).bipush(62).putfield("OpGETFIELD", "f", "I").aload(0).getfield("OpGETFIELD", "f", "I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpGETFIELD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 62) throw new AssertionError("JVMS.7.GETFIELD expected 62, got " + res);
        System.out.println("JVMS.7.GETFIELD passed");
    }
}
