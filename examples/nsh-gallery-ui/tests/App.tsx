import { mount, signal, Text, View } from "nsh";
import { Window } from "nsh/desktop";
import { colorScheme, setColorScheme } from "nsh";
import { Button, Card, colors, GalleryThemeScope, Segmented, Toggle } from "..";

/** Shows `scheme`, and the DTCG 2025.10 token values for it (`GalleryThemeScope`). */
function show(scheme: "light" | "dark") {
  setColorScheme(scheme);
}

function App() {
  const presses = signal(0);
  const checked = signal(false);
  const mode = signal("first");
  return (
    <GalleryThemeScope style={{ flex: 1 }}>
      <View style={{ flex: 1, padding: 20, gap: 12, backgroundColor: colors.background }}>
        <Text style={{ color: colors.text }}>{`appearance ${colorScheme()}`}</Text>
        <Button label={`Pressed ${presses()}`} onPress={() => presses.update((n) => n + 1)} />
        <Toggle label="Feature" value={checked()} onChange={(value) => checked.set(value)} />
        <Text>{`Feature ${checked()}`}</Text>
        <Segmented options={[{ value: "first", label: "First" }, { value: "second", label: "Second" }]} value={mode()} onChange={(value) => mode.set(value)} />
        <Text>{`Selected ${mode()}`}</Text>
        <Card title="Shared card"><Text>Inside the shared inset</Text></Card>
        <Button label="Change appearance" onPress={() => show(colorScheme() === "dark" ? "light" : "dark")} />
      </View>
    </GalleryThemeScope>
  );
}
mount(() => <Window id="main">{App}</Window>);
