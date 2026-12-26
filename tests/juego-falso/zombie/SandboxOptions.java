package zombie;

import java.util.ArrayList;
import java.util.function.Supplier;

public class SandboxOptions {
    private static final int LONGEST = 27;
    public static final double HIGH = 4.0;
    public static int notInlined = Integer.parseInt("3");
    private static final boolean DEBUG = Boolean.getBoolean("debug");

    private final ArrayList<SandboxOption> options = new ArrayList<>();

    /** Written as the game always has. */
    public final BooleanSandboxOption plain = this.newBooleanOption("Plain", true);
    public final EnumSandboxOption plainEnum = (EnumSandboxOption) this.newEnumOption("PlainEnum", 6, 2)
        .setTranslation("PlainName").setValueTranslation("PlainValues");
    public final IntegerSandboxOption fromConstant = this.newIntegerOption("FromConstant", 1, LONGEST, 4);
    public final DoubleSandboxOption real = this.newDoubleOption("Real", 0.01, HIGH, 1);
    /** An enum's constants counted, and one of them picked by its place. */
    public final EnumSandboxOption counted = this.newEnumOption("Counted", Pace.values().length, Pace.NORMAL.ordinal() + 1);
    public final StrongEnumSandboxOption<Pace> strong = this.newEnumOption("Strong", Pace.class, Pace.FAST);
    /** Built without its factory method. */
    public final EnumSandboxOption direct = new EnumSandboxOption(this, "Direct", 5, 3);
    public final IntegerSandboxOption chosen = this.newIntegerOption("Chosen", 0, DEBUG ? 1000 : 100, 10);
    /** Made by a helper. */
    public final EnumSandboxOption helped = this.makeEnum("Helped", 9);
    public final Lore lore = new Lore();
    public final StringSandboxOption text;
    public final BooleanSandboxOption unreadable = this.newBooleanOption(System.getProperty("name"), true);

    public SandboxOptions(Supplier<String> nothing) {
        this("later", 40);
    }

    private SandboxOptions(String word, int length) {
        this.text = this.newStringOption("Text", word, length);
        this.declareTheRest(length);
        this.loadGameFile("Apocalypse");
    }

    private void declareTheRest(int length) {
        int half = length / 2;
        for (int i = 0; i < 1; i++) {
            this.newIntegerOption("Rest", -half, half, 0).setTranslation("RestName");
        }
    }

    private EnumSandboxOption makeEnum(String name, int values) {
        EnumSandboxOption made = this.newEnumOption(name, values, 1);
        made.setTranslation(name + "Shown");
        return made;
    }

    private boolean loadGameFile(String name) {
        return name.isEmpty();
    }

    private BooleanSandboxOption newBooleanOption(String name, boolean value) {
        return new BooleanSandboxOption(this, name, value);
    }

    private IntegerSandboxOption newIntegerOption(String name, int min, int max, int value) {
        return new IntegerSandboxOption(this, name, min, max, value);
    }

    private DoubleSandboxOption newDoubleOption(String name, double min, double max, double value) {
        return new DoubleSandboxOption(this, name, min, max, value);
    }

    private EnumSandboxOption newEnumOption(String name, int values, int value) {
        return new EnumSandboxOption(this, name, values, value);
    }

    private <E extends Enum<E>> StrongEnumSandboxOption<E> newEnumOption(String name, Class<E> type, E value) {
        return new StrongEnumSandboxOption<>(this, name, type, value);
    }

    private StringSandboxOption newStringOption(String name, String value, int length) {
        return new StringSandboxOption(this, name, value, length);
    }

    public final class Lore {
        public final EnumSandboxOption speed = SandboxOptions.this.newEnumOption("Lore.Speed", 4, 2);
        public final BooleanSandboxOption doors = new BooleanSandboxOption(SandboxOptions.this, "Lore.Doors", false);

        private Lore() {
        }
    }

    public abstract static class SandboxOption {
        SandboxOption(SandboxOptions owner, String name) {
            owner.options.add(this);
        }

        SandboxOption setTranslation(String text) {
            return this;
        }

        SandboxOption setValueTranslation(String text) {
            return this;
        }
    }

    public static class BooleanSandboxOption extends SandboxOption {
        BooleanSandboxOption(SandboxOptions owner, String name, boolean value) {
            super(owner, name);
        }
    }

    public static class IntegerSandboxOption extends SandboxOption {
        IntegerSandboxOption(SandboxOptions owner, String name, int min, int max, int value) {
            super(owner, name);
        }
    }

    public static class DoubleSandboxOption extends SandboxOption {
        DoubleSandboxOption(SandboxOptions owner, String name, double min, double max, double value) {
            super(owner, name);
        }
    }

    public static class EnumSandboxOption extends SandboxOption {
        EnumSandboxOption(SandboxOptions owner, String name, int values, int value) {
            super(owner, name);
        }
    }

    public static class StrongEnumSandboxOption<E extends Enum<E>> extends SandboxOption {
        StrongEnumSandboxOption(SandboxOptions owner, String name, Class<E> type, E value) {
            super(owner, name);
        }
    }

    public static class StringSandboxOption extends SandboxOption {
        StringSandboxOption(SandboxOptions owner, String name, String value, int length) {
            super(owner, name);
        }
    }
}
