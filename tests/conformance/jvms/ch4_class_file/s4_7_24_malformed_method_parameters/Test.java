import java.lang.reflect.MalformedParametersException;
import java.lang.reflect.Method;
import support.ClassBuilder;
import support.MemoryLoader;

public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("BadMethodParams").withDefaultConstructor();
        int classCpIdx = cb.cp().classInfo("java/lang/String");
        ClassBuilder.Member m = cb.addMethod(
                ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "target", "(I)V");
        // Minimal valid Code attribute: max_stack=0, max_locals=1, code_length=1 (return), exceptions=0, attrs=0
        byte[] codeAttr = new byte[] {
            0, 0,
            0, 1,
            0, 0, 0, 1,
            (byte) 0xB1,
            0, 0,
            0, 0
        };
        m.attributes.add(new ClassBuilder.Attribute(cb.cp().utf8("Code"), codeAttr));
        // MethodParameters: parameters_count = 1, name_index = classCpIdx (wrong CP tag), access_flags = 0
        byte[] badAttr = new byte[] {
            1,
            (byte) ((classCpIdx >>> 8) & 0xFF), (byte) (classCpIdx & 0xFF),
            0, 0
        };
        m.attributes.add(new ClassBuilder.Attribute(cb.cp().utf8("MethodParameters"), badAttr));

        MemoryLoader loader = new MemoryLoader();
        Class<?> cls = loader.define("BadMethodParams", cb.build());
        Method method = cls.getDeclaredMethod("target", int.class);
        try {
            method.getParameters();
            System.out.println("UNEXPECTED_OK");
        } catch (MalformedParametersException e) {
            System.out.println("CAUGHT:MalformedParametersException");
        } catch (Throwable t) {
            System.out.println("CAUGHT:" + t.getClass().getName());
        }
    }
}
