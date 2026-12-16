// A case of the API's test suite (docs/dev/compatibility.md): `text-<step>`
// takes its line height from the theme's `text-<step>--line-height`, as
// Tailwind 4's `--text-*--line-height`. `text-sm/6` and `leading-*` keep
// their own. Without such a token the line height is the step's; a
// `ThemeScope`'s `tokens` changes it while the app runs, and `null` gives
// the step's back. (Unitless multiples via `ResolvedTokens::mark_unitless`
// are tested in `nsh-tailwind` unit tests.)
import { Text, ThemeScope, View, signal } from "nsh";

const lengths: Record<string, unknown> = {
  "text-sm--line-height": 22,
  "text-lg--line-height": 32,
};

function BaseTokenLineHeights() {
  const tokens = signal<Record<string, unknown> | null>(null);
  return (
    <ThemeScope tokens={tokens()} style={{ flex: 1, paddingTop: 64 }}>
      <Text testID="line-step" class="text-sm">
        A step's line height
      </Text>
      <Text testID="line-large" class="text-lg">
        A larger step
      </Text>
      <Text testID="line-modifier" class="text-sm/6">
        A modifier's line height
      </Text>
      <Text testID="line-leading" class="leading-tight text-sm">
        A leading's line height
      </Text>
      <View testID="set-lengths" onPress={() => tokens.set(lengths)}>
        <Text>Line heights as lengths</Text>
      </View>
      <View testID="unset-line-heights" onPress={() => tokens.set(null)}>
        <Text>The steps' line heights</Text>
      </View>
    </ThemeScope>
  );
}

export default BaseTokenLineHeights;
