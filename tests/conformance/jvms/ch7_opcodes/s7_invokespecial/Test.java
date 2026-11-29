import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpInvokespecial");
        cb.withMethod(9, "run", "()I", 3, 0, c -> c.newObject("java/lang/StringBuilder").dup().ldcString("hi").invokespecial("java/lang/StringBuilder", "<init>", "(Ljava/lang/String;)V").invokevirtual("java/lang/StringBuilder", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpInvokespecial", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 2) throw new AssertionError("JVMS.7.INVOKESPECIAL expected 2, got " + res);
        System.out.println("JVMS.7.INVOKESPECIAL passed");
    }
}
