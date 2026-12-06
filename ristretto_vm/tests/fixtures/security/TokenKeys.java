import java.security.MessageDigest;
import java.util.Arrays;
import sun.security.pkcs11.wrapper.*;
import static sun.security.pkcs11.wrapper.PKCS11Constants.*;

public class TokenKeys {
    private static void check(boolean condition, String message) {
        if (!condition) throw new AssertionError(message);
    }

    private static CK_ATTRIBUTE[] template(byte[] value, boolean sensitive) {
        return new CK_ATTRIBUTE[]{
            new CK_ATTRIBUTE(CKA_CLASS, CKO_SECRET_KEY), new CK_ATTRIBUTE(CKA_KEY_TYPE, CKK_AES),
            new CK_ATTRIBUTE(CKA_VALUE, value), new CK_ATTRIBUTE(CKA_SENSITIVE, sensitive),
            new CK_ATTRIBUTE(CKA_EXTRACTABLE, true), new CK_ATTRIBUTE(CKA_TOKEN, false)
        };
    }

    private static byte[] value(PKCS11 token, long session, long key) throws Exception {
        CK_ATTRIBUTE[] attrs = {new CK_ATTRIBUTE(CKA_VALUE), new CK_ATTRIBUTE(CKA_KEY_TYPE)};
        token.C_GetAttributeValue(session, key, attrs);
        check(attrs[1].getLong() == CKK_AES, "key type");
        return attrs[0].getByteArray();
    }

    private static void checkDigests(PKCS11 token, long session, long key, byte[] material) throws Exception {
        byte[] input = {0, 5, 6, 7, 0};
        byte[] out = new byte[34];
        CK_MECHANISM sha256 = new CK_MECHANISM(CKM_SHA256);
        MessageDigest reference = MessageDigest.getInstance("SHA-256", "SUN");

        byte[] expected = reference.digest(Arrays.copyOfRange(input, 1, 4));
        Arrays.fill(out, (byte) 0x7e);
        int written = token.C_DigestSingle(session, sha256, input, 1, 3, out, 1, 32);
        check(written == 32 && Arrays.equals(expected, Arrays.copyOfRange(out, 1, 33)), "single-part digest");
        check(out[0] == 0x7e && out[33] == 0x7e, "digest output bounds");

        token.C_DigestInit(session, sha256);
        token.C_DigestUpdate(session, 0, input, 1, 3);
        token.C_DigestKey(session, key);
        written = token.C_DigestFinal(session, out, 1, 32);
        reference.update(input, 1, 3);
        check(written == 32 && Arrays.equals(reference.digest(material), Arrays.copyOfRange(out, 1, 33)),
                "multipart digest with token-resident key");
        check(out[0] == 0x7e && out[33] == 0x7e, "multipart digest output bounds");
    }

    public static void main(String[] args) throws Exception {
        PKCS11 token = PKCS11.getInstance(System.getProperty("test.token"), "C_GetFunctionList", null, false);
        long[] slots = token.C_GetSlotList(true);
        check(slots.length == 1 && Arrays.equals(slots, token.C_GetSlotList(false)), "token slot list");
        long session = token.C_OpenSession(slots[0], CKF_RW_SESSION | CKF_SERIAL_SESSION, null, null);
        try {
            check(token.C_GetSessionInfo(session).slotID == slots[0], "session slot");
            token.C_Login(session, CKU_USER, "1234".toCharArray());
            byte[] wrappingKey = new byte[16];
            Arrays.fill(wrappingKey, (byte) 0x8e);
            long wrapping = token.C_CreateObject(session, template(wrappingKey, false));
            checkDigests(token, session, wrapping, wrappingKey);
            byte[] material = new byte[16];
            for (int i = 0; i < material.length; i++) material[i] = (byte) (i + 1);
            CK_MECHANISM mechanism = new CK_MECHANISM(CKM_AES_CBC_PAD, new byte[16]);

            for (boolean sensitive : new boolean[]{false, true}) {
                long original = token.C_CreateObject(session, template(material, sensitive));
                token.C_SetAttributeValue(session, original, new CK_ATTRIBUTE[]{new CK_ATTRIBUTE(CKA_ID, new byte[]{7, 9})});
                CK_ATTRIBUTE[] id = {new CK_ATTRIBUTE(CKA_ID)};
                token.C_GetAttributeValue(session, original, id);
                check(Arrays.equals(id[0].getByteArray(), new byte[]{7, 9}), "updated id");
                byte[] wrapped = token.C_WrapKey(session, mechanism, wrapping, original);
                check(wrapped.length == 32, "padded wrapped key");
                CK_ATTRIBUTE[] unwrappedAttrs = {new CK_ATTRIBUTE(CKA_CLASS, CKO_SECRET_KEY),
                        new CK_ATTRIBUTE(CKA_KEY_TYPE, CKK_AES), new CK_ATTRIBUTE(CKA_SENSITIVE, false)};
                long unwrapped = token.C_UnwrapKey(session, mechanism, wrapping, wrapped, unwrappedAttrs);
                check(Arrays.equals(value(token, session, unwrapped), material), "unwrapped key value");
                token.C_DestroyObject(session, unwrapped);

                byte[] info = token.getNativeKeyInfo(session, original, sensitive ? wrapping : 0, sensitive ? mechanism : null);
                check(info != null && info.length > 0, "serialized native key");
                token.C_DestroyObject(session, original);
                long restored = token.createNativeKey(session, info, sensitive ? wrapping : 0, sensitive ? mechanism : null);
                check(Arrays.equals(token.C_WrapKey(session, mechanism, wrapping, restored), wrapped), "restored key material");
                token.C_DestroyObject(session, restored);
            }
            token.C_DestroyObject(session, wrapping);
            token.C_Logout(session);
        } finally {
            token.C_CloseSession(session);
            token.C_Finalize(null);
        }
        System.out.println("token key round trips passed");
    }
}
