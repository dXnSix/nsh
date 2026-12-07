// A case of the API's test suite (docs/dev/compatibility.md): a `ThemeScope`
// sets the appearance (`colorScheme()`) of the subtree it holds.
import { Text, ThemeScope, View, colorScheme } from "nsh";

function BaseThemeScope() {
  return (
    <View style={{ flex: 1, paddingTop: 64 }}>
      <Text>{`outside ${colorScheme()}`}</Text>
      <ThemeScope appearance="dark">
        <Text>{`inside ${colorScheme()}`}</Text>
      </ThemeScope>
    </View>
  );
}

export default BaseThemeScope;
