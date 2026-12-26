package zombie.characters;

/** An enum the engine has with one constant less. */
public enum Mood {
    CALM, CURIOUS, SLEEPY;

    public boolean isGood() {
        return this != SLEEPY;
    }
}
