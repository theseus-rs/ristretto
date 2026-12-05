import java.lang.reflect.Method;
import java.util.Properties;

public class Test {
    public static void main(String[] args) throws Exception {
        Class<?> vmSupport = Class.forName("sun.misc.VMSupport");
        Method getTmpDir = vmSupport.getMethod("getVMTemporaryDirectory");
        Method getAgentProps = vmSupport.getMethod("getAgentProperties");

        String tmpDir = (String) getTmpDir.invoke(null);
        System.out.println("tmpDir.nonEmpty=" + (tmpDir != null && !tmpDir.isEmpty()));

        Properties props = (Properties) getAgentProps.invoke(null);
        System.out.println("agentProps.nonNull=" + (props != null));

        Class<?> messageUtils = Class.forName("sun.misc.MessageUtils");
        Method toStdout = messageUtils.getMethod("toStdout", String.class);
        Method toStderr = messageUtils.getMethod("toStderr", String.class);
        toStdout.invoke(null, new Object[] { null });
        toStderr.invoke(null, new Object[] { null });
        System.out.flush();
        toStdout.invoke(null, "message-utils-stdout-ok\n");
    }
}
