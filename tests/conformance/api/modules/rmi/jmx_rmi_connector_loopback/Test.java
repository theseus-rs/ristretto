import java.lang.management.ManagementFactory;
import java.net.ServerSocket;
import java.rmi.registry.LocateRegistry;
import java.rmi.registry.Registry;
import java.rmi.server.UnicastRemoteObject;
import javax.management.MBeanServer;
import javax.management.MBeanServerConnection;
import javax.management.ObjectName;
import javax.management.remote.JMXConnector;
import javax.management.remote.JMXConnectorFactory;
import javax.management.remote.JMXConnectorServer;
import javax.management.remote.JMXConnectorServerFactory;
import javax.management.remote.JMXServiceURL;

public class Test {
    public interface CounterMBean {
        int getValue();
        void increment();
    }

    public static final class Counter implements CounterMBean {
        private int value = 41;

        @Override
        public int getValue() {
            return value;
        }

        @Override
        public void increment() {
            value++;
        }
    }

    public static void main(String[] args) throws Exception {
        System.setProperty("java.rmi.server.hostname", "127.0.0.1");
        int port;
        try (ServerSocket ss = new ServerSocket(0)) {
            port = ss.getLocalPort();
        }
        Registry reg = LocateRegistry.createRegistry(port);
        MBeanServer mbs = ManagementFactory.getPlatformMBeanServer();
        ObjectName name = new ObjectName("ristretto.test:type=Counter");
        mbs.registerMBean(new Counter(), name);
        JMXServiceURL url = new JMXServiceURL(
            "service:jmx:rmi:///jndi/rmi://127.0.0.1:" + port + "/jmxrmi"
        );
        JMXConnectorServer server = JMXConnectorServerFactory.newJMXConnectorServer(url, null, mbs);
        try {
            server.start();
            try (JMXConnector client = JMXConnectorFactory.connect(url)) {
                MBeanServerConnection conn = client.getMBeanServerConnection();
                System.out.println("BEFORE:" + conn.getAttribute(name, "Value"));
                conn.invoke(name, "increment", null, null);
                System.out.println("AFTER:" + conn.getAttribute(name, "Value"));
            }
        } finally {
            try {
                server.stop();
            } catch (Exception ignored) {
            }
            try {
                mbs.unregisterMBean(name);
            } catch (Exception ignored) {
            }
            try {
                UnicastRemoteObject.unexportObject(reg, true);
            } catch (Exception ignored) {
            }
        }
    }
}
