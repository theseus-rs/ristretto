import java.lang.management.ManagementFactory;
import javax.management.MBeanInfo;
import javax.management.MBeanOperationInfo;
import javax.management.MBeanServer;
import javax.management.ObjectName;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        MBeanServer server = ManagementFactory.getPlatformMBeanServer();
        ObjectName name = new ObjectName("com.sun.management:type=DiagnosticCommand");
        Checks.assertTrue(server.isRegistered(name), "DiagnosticCommand MBean registered");

        MBeanInfo info = server.getMBeanInfo(name);
        MBeanOperationInfo[] ops = info.getOperations();
        Checks.assertTrue(ops != null && ops.length > 0, "DiagnosticCommand operations non-empty");

        String[] emptyArgs = new String[0];
        Object[] params = new Object[] { emptyArgs };
        String[] sig = new String[] { String[].class.getName() };

        String helpOut = (String) server.invoke(name, "help", params, sig);
        Checks.assertTrue(helpOut != null && helpOut.contains("VM.version"), "help lists VM.version");

        String versionOut = (String) server.invoke(name, "vmVersion", params, sig);
        Checks.assertTrue(versionOut != null && !versionOut.trim().isEmpty(), "vmVersion non-empty");

        String uptimeOut = (String) server.invoke(name, "vmUptime", params, sig);
        Checks.assertTrue(uptimeOut != null && uptimeOut.contains("s"), "vmUptime contains seconds");

        String flagsOut = (String) server.invoke(name, "vmFlags", params, sig);
        Checks.assertTrue(flagsOut != null, "vmFlags non-null");

        String threadsOut = (String) server.invoke(name, "threadPrint", params, sig);
        Checks.assertTrue(threadsOut != null && !threadsOut.trim().isEmpty(), "threadPrint non-empty");

        System.out.println("API.MODULES.MANAGEMENT_DIAGNOSTIC_COMMANDS passed");
    }
}
