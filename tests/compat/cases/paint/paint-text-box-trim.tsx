// A case of the API's test suite (docs/dev/compatibility.md): `textBoxTrim`
// and `textBoxEdge` trim the over/under half-leading of a text block (or
// optically center cap-to-baseline ink inside the full line height), and
// `text-valign-*` / `writing-*` / `text-box-*` provide Tailwind parity.
import { Text, View } from "nsh";

function App() {
  return (
    <View style={{ flex: 1, paddingTop: 64 }}>
      <Text testID="normal" style={{ alignSelf: "flex-start", fontSize: 20, lineHeight: 28, textBoxTrim: "none" }}>
        Cap
      </Text>
      <Text testID="optical" style={{ alignSelf: "flex-start", fontSize: 20, lineHeight: 28, textBoxTrim: "optical" }}>
        Cap
      </Text>
      <Text
        testID="trim-cap"
        style={{
          alignSelf: "flex-start",
          fontSize: 20,
          lineHeight: 28,
          textBoxTrim: "trim-both",
          textBoxEdge: "cap alphabetic",
        }}
      >
        Cap
      </Text>
      <Text
        testID="trim-ex"
        style={{
          alignSelf: "flex-start",
          fontSize: 20,
          lineHeight: 28,
          textBoxTrim: "trim-both",
          textBoxEdge: "ex alphabetic",
        }}
      >
        Cap
      </Text>
      <Text
        testID="trim-start"
        style={{
          alignSelf: "flex-start",
          fontSize: 20,
          lineHeight: 28,
          textBoxTrim: "trim-start",
          textBoxEdge: "cap alphabetic",
        }}
      >
        Cap
      </Text>
      <Text
        testID="trim-end"
        style={{
          alignSelf: "flex-start",
          fontSize: 20,
          lineHeight: 28,
          textBoxTrim: "trim-end",
          textBoxEdge: "cap alphabetic",
        }}
      >
        Cap
      </Text>
      <Text testID="tw-cap" class="self-start text-box-cap" style={{ fontSize: 20, lineHeight: 28 }}>
        Cap
      </Text>
      <Text testID="tw-optical" class="self-start text-box-optical" style={{ fontSize: 20, lineHeight: 28 }}>
        Cap
      </Text>
      <Text testID="tw-valign" class="text-valign-center writing-rtl" style={{ height: 60 }}>
        Aligned
      </Text>
    </View>
  );
}

export default App;
