package zombie.input;

public class KeybindId {
    public static final KeybindId AIM = KeybindId.make("base", "Aim");
    public static final KeybindId MELEE = KeybindId.make("base", "Melee");
    public static final KeybindId MAIN_MENU = KeybindId.make("base", "Main Menu");
    /** Not among those the engine knows. */
    public static final KeybindId WAVE_HAND = KeybindId.make("base", "WaveHand");
    public static final KeybindId STRANGE_ONE = KeybindId.strange();

    private final String id;

    private KeybindId(String id) {
        this.id = id;
    }

    private static KeybindId make(String group, String id) {
        return new KeybindId(id);
    }

    private static KeybindId strange() {
        return new KeybindId("?");
    }

    public String getId() {
        return this.id;
    }
}
