import support.*;
import java.io.ByteArrayOutputStream;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("LvtClass");
        cb.withMethod(9, "add", "(II)I", 2, 2, c -> {
            c.iload(0).iload(1).iadd().ireturn();
            ByteArrayOutputStream lvt = new ByteArrayOutputStream();
            ClassBuilder.writeU2(lvt, 1); // 1 entry
            ClassBuilder.writeU2(lvt, 0); // start_pc
            ClassBuilder.writeU2(lvt, 4); // length
            ClassBuilder.writeU2(lvt, cb.cp().utf8("a"));
            ClassBuilder.writeU2(lvt, cb.cp().utf8("I"));
            ClassBuilder.writeU2(lvt, 0); // index
            c.withCodeAttribute("LocalVariableTable", lvt.toByteArray());
        });
        Class<?> cls = new MemoryLoader().define("LvtClass", cb.build());
        if ((Integer) cls.getMethod("add", int.class, int.class).invoke(null, 3, 4) != 7) throw new AssertionError();
        System.out.println("JVMS.4.7.13 passed");
    }
}
