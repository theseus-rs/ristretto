import java.io.*;
import java.util.*;
import support.Checks;

public class Test {
    enum Day { MON, TUE, WED }

    public static void main(String[] args) throws Exception {
        // IdentityHashMap uses == instead of equals()
        IdentityHashMap<String, Integer> ihm = new IdentityHashMap<String, Integer>();
        String s1 = new String("dup");
        String s2 = new String("dup");
        ihm.put(s1, 1);
        ihm.put(s2, 2);
        Checks.assertEquals(ihm.size(), 2, "IdentityHashMap distinguishes equal non-identical strings");
        Checks.assertEquals(ihm.get(s1).intValue(), 1, "s1");
        Checks.assertEquals(ihm.get(s2).intValue(), 2, "s2");

        // EnumMap
        EnumMap<Day, String> em = new EnumMap<Day, String>(Day.class);
        em.put(Day.WED, "w");
        em.put(Day.MON, "m");
        Checks.assertEquals(em.keySet().toString(), "[MON, WED]", "EnumMap natural enum order");
        Checks.assertThrows(NullPointerException.class, () -> em.put(null, "x"), "EnumMap rejects null key");

        // Properties defaults & store/load round-trip
        Properties defaults = new Properties();
        defaults.setProperty("host", "localhost");
        defaults.setProperty("port", "8080");
        Properties props = new Properties(defaults);
        props.setProperty("port", "9090");
        Checks.assertEquals(props.getProperty("host"), "localhost", "inherited default");
        Checks.assertEquals(props.getProperty("port"), "9090", "overridden property");

        StringWriter sw = new StringWriter();
        props.store(sw, "test-props");
        Properties reloaded = new Properties();
        reloaded.load(new StringReader(sw.toString()));
        Checks.assertEquals(reloaded.getProperty("port"), "9090", "reloaded port");
        Checks.assertTrue(reloaded.getProperty("host") == null, "defaults not stored");

        System.out.println("API.UTIL.MAP_SPECIALIZED passed");
    }
}
