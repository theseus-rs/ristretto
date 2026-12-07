import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.ObjectInputStream;
import java.io.ObjectOutputStream;

public class Test {
    public static void main(String[] args) throws Exception {
        StackTraceElement explicit = new StackTraceElement(
                "app", "demo.mod", "1.2.3", "demo.Worker", "run", "Worker.java", 42);
        System.out.println("MOD:" + explicit.getModuleName()
                + "|VER:" + explicit.getModuleVersion()
                + "|CL:" + explicit.getClassLoaderName()
                + "|STR:" + explicit.toString());

        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(explicit);
        }
        StackTraceElement decoded;
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            decoded = (StackTraceElement) ois.readObject();
        }
        System.out.println("ROUNDTRIP_EQ:" + explicit.equals(decoded)
                + "|MOD:" + decoded.getModuleName()
                + "|VER:" + decoded.getModuleVersion()
                + "|CL:" + decoded.getClassLoaderName());

        // Capture a real JDK java.base frame via an exception thrown inside java.lang.Integer.parseInt.
        StackTraceElement baseFrame = null;
        try {
            Integer.parseInt("not-an-int");
        } catch (NumberFormatException e) {
            for (StackTraceElement ste : e.getStackTrace()) {
                if ("java.lang.Integer".equals(ste.getClassName())) {
                    baseFrame = ste;
                    break;
                }
            }
        }
        System.out.println("BASE_MOD:" + (baseFrame == null ? "null" : baseFrame.getModuleName()));
        System.out.println("BASE_HAS_VER:" + (baseFrame != null && baseFrame.getModuleVersion() != null && !baseFrame.getModuleVersion().isEmpty()));
    }
}
