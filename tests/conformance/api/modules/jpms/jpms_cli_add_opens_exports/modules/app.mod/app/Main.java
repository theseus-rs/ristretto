package app;

import java.lang.reflect.Field;
import lib.api.InternalAccess;

public class Main {
    public static void main(String[] args) throws Exception {
        Module appMod = Main.class.getModule();
        Module libMod = InternalAccess.class.getModule();
        if (!libMod.isOpen("lib.internal", appMod)) {
            throw new AssertionError("lib.internal must be open to app.mod via --add-opens");
        }
        Field f = InternalAccess.internalClass().getDeclaredField("SECRET");
        f.setAccessible(true);
        Object val = f.get(null);
        if (!"unlocked-by-add-opens".equals(val)) {
            throw new AssertionError("unexpected value: " + val);
        }
        System.out.println("API.MODULES.JPMS_CLI_ADD_OPENS_EXPORTS passed");
    }
}
