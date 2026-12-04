import java.io.ByteArrayOutputStream;
import java.lang.reflect.RecordComponent;
import support.*;

public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("DynRecord")
            .majorVersion(61)
            .access(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_FINAL | ClassBuilder.ACC_SUPER)
            .superClass("java/lang/Record");
        ClassBuilder.ConstantPool cp = cb.cp();
        cb.withField(ClassBuilder.ACC_PRIVATE | ClassBuilder.ACC_FINAL, "x", "I");
        cb.withField(ClassBuilder.ACC_PRIVATE | ClassBuilder.ACC_FINAL, "name", "Ljava/lang/String;");

        ByteArrayOutputStream recAttr = new ByteArrayOutputStream();
        ClassBuilder.writeU2(recAttr, 2);
        ClassBuilder.writeU2(recAttr, cp.utf8("x"));
        ClassBuilder.writeU2(recAttr, cp.utf8("I"));
        ClassBuilder.writeU2(recAttr, 0);
        ClassBuilder.writeU2(recAttr, cp.utf8("name"));
        ClassBuilder.writeU2(recAttr, cp.utf8("Ljava/lang/String;"));
        ClassBuilder.writeU2(recAttr, 0);
        cb.withAttribute("Record", recAttr.toByteArray());

        Class<?> cls = new MemoryLoader().define("DynRecord", cb.build());
        Checks.assertTrue(cls.isRecord(), "class with Record attribute extending java.lang.Record isRecord()");
        RecordComponent[] comps = cls.getRecordComponents();
        Checks.assertEquals(comps.length, 2, "record component count");
        Checks.assertEquals(comps[0].getName(), "x", "first component name");
        Checks.assertEquals(comps[0].getType(), int.class, "first component type");
        Checks.assertEquals(comps[1].getName(), "name", "second component name");
        Checks.assertEquals(comps[1].getType(), String.class, "second component type");
        System.out.println("JVMS.4.7.30.RECORD_CLASSFILE_META passed");
    }
}
