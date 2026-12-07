import java.io.ByteArrayOutputStream;
import support.ClassBuilder;
import support.MemoryLoader;

public class Test {
    public static void main(String[] args) throws Exception {
        // A class with a Record attribute that does NOT extend java.lang.Record is NOT a record per JVMS 4.7.30.
        ClassBuilder cb = ClassBuilder.of("FakeRecord")
                .majorVersion(61)
                .access(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_FINAL | ClassBuilder.ACC_SUPER)
                .withDefaultConstructor();
        ByteArrayOutputStream recAttr = new ByteArrayOutputStream();
        ClassBuilder.writeU2(recAttr, 1);
        ClassBuilder.writeU2(recAttr, cb.cp().utf8("x"));
        ClassBuilder.writeU2(recAttr, cb.cp().utf8("I"));
        ClassBuilder.writeU2(recAttr, 0);
        cb.withAttribute("Record", recAttr.toByteArray());

        MemoryLoader loader = new MemoryLoader();
        Class<?> fake = loader.define("FakeRecord", cb.build());
        System.out.println("FAKE_IS_RECORD:" + fake.isRecord());
        System.out.println("FAKE_COMPONENTS_NULL:" + (fake.getRecordComponents() == null));

        // A class extending java.lang.Record WITHOUT a Record attribute is also NOT a record.
        ClassBuilder cb2 = ClassBuilder.of("NoAttrRecord")
                .majorVersion(61)
                .superClass("java/lang/Record")
                .access(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_FINAL | ClassBuilder.ACC_SUPER);
        Class<?> noAttr = loader.define("NoAttrRecord", cb2.build());
        System.out.println("NOATTR_IS_RECORD:" + noAttr.isRecord());
        System.out.println("NOATTR_COMPONENTS_NULL:" + (noAttr.getRecordComponents() == null));
    }
}
