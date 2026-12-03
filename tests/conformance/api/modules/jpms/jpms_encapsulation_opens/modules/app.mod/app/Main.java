package app;

import java.lang.reflect.*;
import lib.api.Targets;

public class Main {
    private static void check(boolean cond, String msg) {
        if (!cond) throw new AssertionError(msg);
    }

    public static void main(String[] args) throws Exception {
        Module appMod = Main.class.getModule();
        Module libMod = Targets.class.getModule();

        check(!libMod.isOpen("lib.closed", appMod), "lib.closed not open");
        check(libMod.isOpen("lib.opened", appMod), "lib.opened is open");
        check(libMod.isOpen("lib.qual", appMod), "lib.qual open to app.mod");

        Field closedField = Targets.closedClass().getDeclaredField("VALUE");
        boolean rejected = false;
        try {
            closedField.setAccessible(true);
        } catch (InaccessibleObjectException e) {
            rejected = true;
        }
        check(rejected, "closed package rejects setAccessible");

        Field openField = Targets.openedClass().getDeclaredField("VALUE");
        openField.setAccessible(true);
        check("open-ok".equals(openField.get(null)), "opened package allows deep reflection");

        Field qualField = Targets.qualClass().getDeclaredField("VALUE");
        qualField.setAccessible(true);
        check("qual-ok".equals(qualField.get(null)), "qualified open allows deep reflection");

        System.out.println("API.MODULES.JPMS_ENCAPSULATION_OPENS passed");
    }
}
