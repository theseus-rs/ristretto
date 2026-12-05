import java.io.StringReader;
import java.lang.management.ManagementFactory;
import java.util.Properties;
import javax.management.MBeanOperationInfo;
import javax.management.MBeanServer;
import javax.management.ObjectName;
import support.Checks;

public class Test {
    static String invoke(MBeanServer server, ObjectName name, String operation, String... args) throws Exception {
        for (MBeanOperationInfo op : server.getMBeanInfo(name).getOperations()) {
            if (!op.getName().equals(operation)) continue;
            Checks.assertTrue(op.getDescriptor().getFieldValue("dcmd.name") instanceof String, "command name in descriptor");
            if (op.getSignature().length == 0) {
                Checks.assertEquals(0, args.length, "parameterless command");
                return (String) server.invoke(name, operation, null, null);
            }
            Checks.assertEquals(1, op.getSignature().length, "one argument array");
            String type = op.getSignature()[0].getType();
            Checks.assertEquals(String[].class.getName(), type, "diagnostic argument type");
            return (String) server.invoke(name, operation, new Object[]{args}, new String[]{type});
        }
        throw new AssertionError("missing diagnostic operation " + operation);
    }

    public static void main(String[] args) throws Exception {
        MBeanServer server = ManagementFactory.getPlatformMBeanServer();
        ObjectName name = new ObjectName("com.sun.management:type=DiagnosticCommand");
        Checks.assertTrue(server.isRegistered(name), "DiagnosticCommand MBean registered");
        Checks.assertTrue(invoke(server, name, "help").contains("VM.version"), "help lists VM.version");
        String help = invoke(server, name, "help", "VM.flags");
        Checks.assertTrue(help.contains("VM.flags") && help.contains("-all"), "specific command help and options");
        Checks.assertTrue(!invoke(server, name, "vmVersion").trim().isEmpty(), "vmVersion non-empty");
        Checks.assertTrue(invoke(server, name, "vmUptime").contains("s"), "uptime seconds");
        Checks.assertTrue(invoke(server, name, "vmFlags") != null, "VM flags");
        Checks.assertTrue(invoke(server, name, "threadPrint").contains(Thread.currentThread().getName()), "current thread in dump");
        Checks.assertTrue(invoke(server, name, "vmCommandLine").contains("VM Arguments"), "command line heading");

        String key = "diagnostic:key with spaces";
        String value = "  updated\nline\t\\\u2713";
        System.setProperty(key, value);
        try {
            Properties props = new Properties();
            props.load(new StringReader(invoke(server, name, "vmSystemProperties")));
            Checks.assertEquals(value, props.getProperty(key), "current properties round trip through diagnostic output");
            Checks.assertEquals(System.getProperty("java.version"), props.getProperty("java.version"), "Java version");
        } finally {
            System.clearProperty(key);
        }
        Checks.assertEquals("", invoke(server, name, "gcRun"), "explicit GC completes without diagnostic output");
        Checks.assertTrue(invoke(server, name, "gcHeapInfo").contains("used"), "heap utilization after GC");
        System.out.println("API.MODULES.MANAGEMENT_DIAGNOSTIC_COMMANDS passed");
    }
}
