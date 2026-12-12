import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.lang.reflect.RecordComponent;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

public class Test {
    public record Point(int x, String label) {}
    public record Empty() {}

    static int subAInitCount = 0;
    static int subBInitCount = 0;
    static int ifaceImplInitCount = 0;

    public static sealed class Base permits SubA, SubB {}
    public static final class SubA extends Base {
        static { subAInitCount++; }
    }
    public static final class SubB extends Base {
        static { subBInitCount++; }
    }

    public sealed interface Shape permits Circle {}
    public static final class Circle implements Shape {
        static { ifaceImplInitCount++; }
    }

    private static byte[] buildFakeRecordClassBytes(String internalName, int accessFlags) throws Exception {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        DataOutputStream out = new DataOutputStream(baos);
        out.writeInt(0xCAFEBABE);
        out.writeShort(0);
        out.writeShort(61); // Java 17
        out.writeShort(5);  // cp count (1..4)
        // #1 Utf8 internalName
        out.writeByte(1);
        out.writeUTF(internalName);
        // #2 Class #1
        out.writeByte(7);
        out.writeShort(1);
        // #3 Utf8 java/lang/Record
        out.writeByte(1);
        out.writeUTF("java/lang/Record");
        // #4 Class #3
        out.writeByte(7);
        out.writeShort(3);
        // access_flags, this_class, super_class
        out.writeShort(accessFlags);
        out.writeShort(2);
        out.writeShort(4);
        out.writeShort(0); // interfaces_count
        out.writeShort(0); // fields_count
        out.writeShort(0); // methods_count
        out.writeShort(0); // attributes_count (NO Record attribute!)
        out.flush();
        return baos.toByteArray();
    }

    static class ByteLoader extends ClassLoader {
        Class<?> define(String name, byte[] bytes) {
            return defineClass(name, bytes, 0, bytes.length);
        }
    }

    public static void main(String[] args) throws Exception {
        // 1. Valid records
        System.out.println("POINT_IS_RECORD:" + Point.class.isRecord());
        RecordComponent[] pointComps = Point.class.getRecordComponents();
        System.out.println("POINT_COMP_COUNT:" + (pointComps == null ? -1 : pointComps.length));
        System.out.println("EMPTY_IS_RECORD:" + Empty.class.isRecord());
        RecordComponent[] emptyComps = Empty.class.getRecordComponents();
        System.out.println("EMPTY_COMP_COUNT:" + (emptyComps == null ? -1 : emptyComps.length));
        System.out.println("OBJ_IS_RECORD:" + Object.class.isRecord());
        System.out.println("OBJ_COMPS_NULL:" + (Object.class.getRecordComponents() == null));

        // 2. Fake Record subclass without Record attribute (even when ACC_FINAL)
        ByteLoader loader = new ByteLoader();
        Class<?> fakeFinal = loader.define("FakeFinalRecord",
                buildFakeRecordClassBytes("FakeFinalRecord", 0x0011 | 0x0020)); // PUBLIC | FINAL | SUPER
        System.out.println("FAKE_FINAL_IS_RECORD:" + fakeFinal.isRecord());
        System.out.println("FAKE_FINAL_COMPS_NULL:" + (fakeFinal.getRecordComponents() == null));

        Class<?> fakeNonFinal = loader.define("FakeNonFinalRecord",
                buildFakeRecordClassBytes("FakeNonFinalRecord", 0x0001 | 0x0020)); // PUBLIC | SUPER
        System.out.println("FAKE_NONFINAL_IS_RECORD:" + fakeNonFinal.isRecord());
        System.out.println("FAKE_NONFINAL_COMPS_NULL:" + (fakeNonFinal.getRecordComponents() == null));

        // 3. Sealed permitted subclasses must NOT trigger <clinit>
        Class<?>[] basePermitted = Base.class.getPermittedSubclasses();
        List<String> baseNames = new ArrayList<>();
        for (Class<?> c : basePermitted) {
            baseNames.add(c.getSimpleName());
        }
        Collections.sort(baseNames);
        Class<?>[] shapePermitted = Shape.class.getPermittedSubclasses();
        List<String> shapeNames = new ArrayList<>();
        for (Class<?> c : shapePermitted) {
            shapeNames.add(c.getSimpleName());
        }
        Collections.sort(shapeNames);

        System.out.println("BASE_SEALED:" + Base.class.isSealed() + "|PERMITTED:" + baseNames);
        System.out.println("SHAPE_SEALED:" + Shape.class.isSealed() + "|PERMITTED:" + shapeNames);
        System.out.println("NON_SEALED:" + Object.class.isSealed() + "|NULL:" + (Object.class.getPermittedSubclasses() == null));
        System.out.println("CLINIT_COUNTS:" + subAInitCount + "," + subBInitCount + "," + ifaceImplInitCount);
    }
}
