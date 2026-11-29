package android.text;

/** The input-type constants extensions flip text fields with. */
public final class InputType {
    public static final int TYPE_CLASS_TEXT = 0x00000001;
    public static final int TYPE_TEXT_VARIATION_NORMAL = 0x00000000;
    public static final int TYPE_TEXT_VARIATION_URI = 0x00000010;
    public static final int TYPE_TEXT_VARIATION_EMAIL_ADDRESS = 0x00000020;
    public static final int TYPE_TEXT_VARIATION_PASSWORD = 0x00000080;
    public static final int TYPE_TEXT_VARIATION_VISIBLE_PASSWORD = 0x000000d0;
    public static final int TYPE_CLASS_NUMBER = 0x00000002;
    public static final int TYPE_NUMBER_VARIATION_PASSWORD = 0x00000010;

    private InputType() {}
}
