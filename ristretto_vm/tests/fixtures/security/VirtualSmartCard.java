import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.List;
import javax.smartcardio.*;

public class VirtualSmartCard {
    private static void check(boolean condition, String message) {
        if (!condition) throw new AssertionError(message);
    }

    public static void main(String[] args) throws Exception {
        CardTerminals terminals = TerminalFactory.getInstance("PC/SC", null).terminals();
        List<CardTerminal> readers = terminals.list(CardTerminals.State.CARD_PRESENT);
        check(readers.size() == 1 && readers.get(0).getName().equals("Ristretto reader"), "reader list");
        CardTerminal terminal = readers.get(0);
        check(terminal.isCardPresent(), "presence");
        Card card = terminal.connect("T=1");
        check(card.getProtocol().equals("T=1"), "protocol");
        check(Arrays.equals(card.getATR().getBytes(), new byte[]{0x3b, (byte)0x80, 1, (byte)0x81}), "ATR");
        card.beginExclusive();
        try {
            CommandAPDU request = new CommandAPDU(0, 0xca, 0, 0, 2);
            ResponseAPDU basic = card.getBasicChannel().transmit(request);
            check(basic.getSW() == 0x9000 && Arrays.equals(basic.getData(), new byte[]{0, (byte)0xab}), "basic response");
            CardChannel channel = card.openLogicalChannel();
            try {
                check(channel.getChannelNumber() == 1, "logical channel number");
                ByteBuffer response = ByteBuffer.allocate(258);
                int count = channel.transmit(ByteBuffer.wrap(request.getBytes()), response);
                check(count == 4 && response.position() == 4 && response.get(0) == 1, "logical channel response");
            } finally {
                channel.close();
            }
            byte[] payload = {7, -1, 12};
            check(Arrays.equals(payload, card.transmitControlCommand(0x4200002a, payload)), "control response");
        } finally {
            card.endExclusive();
            card.disconnect(false);
        }
        System.out.println("virtual smart card passed");
    }
}
