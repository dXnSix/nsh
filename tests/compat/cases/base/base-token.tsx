// A case of the API's test suite (docs/dev/compatibility.md): `token()` reads
// a design token from the active flat `ResolvedTokens` store (`undefined` when
// no token of that name is installed).
import { Text, View, token } from "nsh";

function App() {
  return (
    <View style={{ flex: 1, paddingTop: 64 }}>
      <Text>{`token up ${String(token("up"))}`}</Text>
      <Text>{`token primary ${String(token("primary"))}`}</Text>
    </View>
  );
}

export default App;
