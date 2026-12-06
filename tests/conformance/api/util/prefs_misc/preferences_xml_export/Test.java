import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.Map;
import java.util.TreeMap;
import java.util.prefs.AbstractPreferences;
import java.util.prefs.BackingStoreException;
import java.util.prefs.PreferenceChangeEvent;
import java.util.prefs.PreferenceChangeListener;

public class Test {
    static final class MemPrefs extends AbstractPreferences {
        private final Map<String, String> values = new TreeMap<String, String>();
        private final Map<String, MemPrefs> children = new TreeMap<String, MemPrefs>();

        MemPrefs(MemPrefs parent, String name) {
            super(parent, name);
        }

        @Override
        protected void putSpi(String key, String value) { values.put(key, value); }
        @Override
        protected String getSpi(String key) { return values.get(key); }
        @Override
        protected void removeSpi(String key) { values.remove(key); }
        @Override
        protected void removeNodeSpi() throws BackingStoreException {
            if (parent() instanceof MemPrefs) {
                ((MemPrefs) parent()).children.remove(name());
            }
        }
        @Override
        protected String[] keysSpi() { return values.keySet().toArray(new String[0]); }
        @Override
        protected String[] childrenNamesSpi() { return children.keySet().toArray(new String[0]); }
        @Override
        protected AbstractPreferences childSpi(String name) {
            MemPrefs child = children.get(name);
            if (child == null) {
                child = new MemPrefs(this, name);
                children.put(name, child);
            }
            return child;
        }
        @Override
        protected void syncSpi() {}
        @Override
        protected void flushSpi() {}
    }

    public static void main(String[] args) throws Exception {
        MemPrefs root = new MemPrefs(null, "");
        final StringBuilder events = new StringBuilder();
        root.addPreferenceChangeListener(new PreferenceChangeListener() {
            @Override
            public void preferenceChange(PreferenceChangeEvent evt) {
                synchronized (events) {
                    events.append(evt.getKey()).append("=").append(evt.getNewValue()).append(";");
                }
            }
        });
        root.put("host", "localhost");
        root.putInt("port", 8080);
        root.putBoolean("tls", true);
        root.node("child").put("mode", "fast");
        root.flush();

        System.out.println("GET:" + root.get("host", "") + ":" + root.getInt("port", 0) + ":" + root.getBoolean("tls", false));
        System.out.println("CHILD:" + root.node("child").get("mode", ""));

        ByteArrayOutputStream xml = new ByteArrayOutputStream();
        root.exportSubtree(xml);
        String xmlStr = new String(xml.toByteArray(), StandardCharsets.UTF_8);
        System.out.println("XML_HAS_HOST:" + xmlStr.contains("localhost") + "|HAS_CHILD:" + xmlStr.contains("fast"));
    }
}
