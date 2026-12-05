import java.util.Arrays;
import javax.smartcardio.ATR;
import javax.smartcardio.CardException;
import javax.smartcardio.CommandAPDU;
import javax.smartcardio.ResponseAPDU;
import javax.smartcardio.TerminalFactory;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        // ISO 7816-4 CommandAPDU & ResponseAPDU encoding/decoding
        CommandAPDU cmd = new CommandAPDU(0x00, 0xA4, 0x04, 0x00, new byte[]{0x01, 0x02, 0x03}, 0x10);
        Checks.assertEquals(0x00, cmd.getCLA(), "CLA");
        Checks.assertEquals(0xA4, cmd.getINS(), "INS");
        Checks.assertEquals(0x04, cmd.getP1(), "P1");
        Checks.assertEquals(0x00, cmd.getP2(), "P2");
        Checks.assertEquals(3, cmd.getNc(), "Nc");
        Checks.assertEquals(0x10, cmd.getNe(), "Ne");
        Checks.assertTrue(Arrays.equals(new byte[]{0x01, 0x02, 0x03}, cmd.getData()), "CommandAPDU data");

        ResponseAPDU rsp = new ResponseAPDU(new byte[]{0x41, 0x42, (byte) 0x90, 0x00});
        Checks.assertEquals(0x90, rsp.getSW1(), "SW1");
        Checks.assertEquals(0x00, rsp.getSW2(), "SW2");
        Checks.assertEquals(0x9000, rsp.getSW(), "SW");
        Checks.assertTrue(Arrays.equals(new byte[]{0x41, 0x42}, rsp.getData()), "ResponseAPDU data");

        // ATR historical bytes parsing (TS=3B, T0=82 => 2 historical bytes, TD1=00, hist=0xCA 0xFE)
        ATR atr = new ATR(new byte[]{0x3B, 0x02, (byte) 0xCA, (byte) 0xFE});
        Checks.assertTrue(Arrays.equals(new byte[]{(byte) 0xCA, (byte) 0xFE}, atr.getHistoricalBytes()), "ATR historical bytes");

        // TerminalFactory PC/SC initialization & graceful handling of no physical readers / service
        TerminalFactory factory = TerminalFactory.getDefault();
        Checks.assertTrue(factory != null, "TerminalFactory.getDefault non-null");
        String type = factory.getType();
        Checks.assertTrue("PC/SC".equals(type) || "None".equals(type), "TerminalFactory type valid: " + type);
        try {
            factory.terminals().list();
        } catch (CardException ignored) {
            // Expected on hosts without smart card readers or active pcscd daemon.
        }

        System.out.println("API.SECURITY.SMARTCARDIO_API passed");
    }
}
