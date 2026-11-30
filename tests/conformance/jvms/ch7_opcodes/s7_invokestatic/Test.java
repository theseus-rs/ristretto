import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpInvokestatic");
        cb.withMethod(9, "run", "()I", 2, 0, c -> c.bipush(-9).invokestatic("java/lang/Math", "abs", "(I)I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpInvokestatic", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 9) throw new AssertionError("JVMS.7.INVOKESTATIC expected 9, got " + res);
        System.out.println("JVMS.7.INVOKESTATIC passed");
    }
}
