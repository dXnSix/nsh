// A case of the API's test suite (docs/dev/compatibility.md): the named
// steps of `rounded-*` and `text-*` read the theme's numbers of the same
// names, as Tailwind 4's `--radius-*` and `--text-*`: `rounded-md` the
// theme's `radius-md` (`rounded` and `rounded-t` its `radius-sm`), `text-sm`
// its `text-sm` as the font size. Without such a token they are Tailwind's
// steps; a `ThemeScope`'s `tokens` changes them while the app runs, and
// `null` gives Tailwind's back. Its script checks each.
import { Text, ThemeScope, View, signal } from "nsh";

const steps: Record<string, unknown> = {
  "radius-sm": 6,
  "radius-md": 8,
  "text-sm": 13,
};

function BaseTokenSteps() {
  const tokens = signal<Record<string, unknown> | null>(null);
  return (
    <ThemeScope tokens={tokens()} style={{ flex: 1, paddingTop: 64 }}>
      <View testID="step-md" class="h-4 rounded-md" />
      <View testID="step-bare" class="h-4 rounded" />
      <View testID="step-top" class="h-4 rounded-t-md" />
      <View testID="step-lg" class="h-4 rounded-lg" />
      <Text testID="step-text" class="text-sm">
        A step's size
      </Text>
      <Text testID="step-text-line" class="text-sm/6">
        A step's size and a line height
      </Text>
      <View testID="set-steps" onPress={() => tokens.set(steps)}>
        <Text>Set the steps</Text>
      </View>
      <View testID="unset-steps" onPress={() => tokens.set(null)}>
        <Text>Tailwind's steps</Text>
      </View>
    </ThemeScope>
  );
}

export default BaseTokenSteps;
