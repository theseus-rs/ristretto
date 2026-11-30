import support.*;
import java.io.ByteArrayOutputStream;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("LvttClass");
        cb.withMethod(9, "size", "(Ljava/util/List;)I", 1, 1, c -> {
            c.aload(0).invokeinterface("java/util/List", "size", "()I", 1).ireturn();
            ByteArrayOutputStream lvtt = new ByteArrayOutputStream();
            ClassBuilder.writeU2(lvtt, 1);
            ClassBuilder.writeU2(lvtt, 0);
            ClassBuilder.writeU2(lvtt, 7);
            ClassBuilder.writeU2(lvtt, cb.cp().utf8("xs"));
            ClassBuilder.writeU2(lvtt, cb.cp().utf8("Ljava/util/List<Ljava/lang/String;>;"));
            ClassBuilder.writeU2(lvtt, 0);
            c.withCodeAttribute("LocalVariableTypeTable", lvtt.toByteArray());
        });
        Class<?> cls = new MemoryLoader().define("LvttClass", cb.build());
        if ((Integer) cls.getMethod("size", java.util.List.class).invoke(null, java.util.Collections.singletonList("a")) != 1) {
            throw new AssertionError();
        }
        System.out.println("JVMS.4.7.14 passed");
    }
}
