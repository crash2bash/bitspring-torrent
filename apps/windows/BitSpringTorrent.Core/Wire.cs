using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;

namespace BitSpringTorrent.Core;

/// <summary>JSON as the engine writes it: snake_case keys, enums as their lower-case names,
/// optionals written as null. Generated at build time, so it needs no reflection (Native AOT).
/// Every type that crosses the door is listed here.</summary>
[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower,
    NumberHandling = JsonNumberHandling.AllowNamedFloatingPointLiterals)]
[JsonSerializable(typeof(Snapshot))]
[JsonSerializable(typeof(TorrentDetails))]
[JsonSerializable(typeof(SettingsView))]
[JsonSerializable(typeof(Settings))]
[JsonSerializable(typeof(Preview))]
[JsonSerializable(typeof(AddOptions))]
[JsonSerializable(typeof(AddOutcome))]
[JsonSerializable(typeof(MoveOutcome))]
[JsonSerializable(typeof(SeedRule))]
[JsonSerializable(typeof(FeedsView))]
[JsonSerializable(typeof(NewTorrent))]
[JsonSerializable(typeof(CreatedTorrent))]
[JsonSerializable(typeof(SourceMeasure))]
[JsonSerializable(typeof(CreateProgress))]
[JsonSerializable(typeof(FeedRule))]
[JsonSerializable(typeof(List<RuleMatch>))]
[JsonSerializable(typeof(Source))]
[JsonSerializable(typeof(List<Source>))]
[JsonSerializable(typeof(List<Notice>))]
[JsonSerializable(typeof(List<int>))]
[JsonSerializable(typeof(List<string>))]
[JsonSerializable(typeof(string))]
[JsonSerializable(typeof(bool))]
[JsonSerializable(typeof(int))]
[JsonSerializable(typeof(JsonNode))]
[JsonSerializable(typeof(JsonObject))]
public sealed partial class Wire : JsonSerializerContext
{
    /// <summary>A JSON object of arguments: <c>Wire.Args(("ids", Wire.List(ids)), ("delete_files", true))</c>.
    /// Keys are the engine's own (snake_case), as crates/door/src/commands.rs reads them.</summary>
    public static JsonObject Args(params (string Key, JsonNode? Value)[] pairs)
    {
        var o = new JsonObject();
        foreach (var (k, v) in pairs) o[k] = v;
        return o;
    }

    public static JsonArray List(IEnumerable<string> items) => new([.. items.Select(i => (JsonNode?)JsonValue.Create(i))]);

    public static JsonArray List(IEnumerable<int> items) => new([.. items.Select(i => (JsonNode?)JsonValue.Create(i))]);

    /// <summary>A value of one of the listed types as a node, to go into arguments.</summary>
    public static JsonNode? Node<T>(T value) =>
        JsonSerializer.SerializeToNode(value, (System.Text.Json.Serialization.Metadata.JsonTypeInfo<T>)Default.GetTypeInfo(typeof(T))!);

    /// <summary>What is different in <paramref name="after"/>, by the names the engine has
    /// for the settings: all that needs saying of a change, the rest staying as the engine
    /// has it.</summary>
    public static JsonObject Changed(Settings before, Settings after)
    {
        var said = new JsonObject();
        if (Node(before) is not JsonObject was || Node(after) is not JsonObject now) return said;
        foreach (var (name, value) in now)
            if (!System.Text.Json.Nodes.JsonNode.DeepEquals(was[name], value)) said[name] = value?.DeepClone();
        return said;
    }

    /// <summary>Whether two sets of settings are the same on the wire (their lists by what
    /// is in them, which the records' own comparison does not look at).</summary>
    public static bool Same(Settings a, Settings b) => System.Text.Json.Nodes.JsonNode.DeepEquals(Node(a), Node(b));

    /// <summary>The enum's name on the wire ("high"), for an argument.</summary>
    public static JsonNode? Node(Core.Priority p) => JsonValue.Create(p switch
    {
        Core.Priority.Low => "low",
        Core.Priority.High => "high",
        _ => "normal",
    });
}

/// <summary>A byte list as the engine writes it, an array of numbers (System.Text.Json's own
/// reading of <c>byte[]</c> is base64).</summary>
public sealed class BytesAsNumbers : JsonConverter<byte[]>
{
    public override byte[] Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options)
    {
        if (reader.TokenType == JsonTokenType.Null) return [];
        if (reader.TokenType != JsonTokenType.StartArray) throw new JsonException("a list of numbers was expected");
        var bytes = new List<byte>();
        while (reader.Read() && reader.TokenType != JsonTokenType.EndArray)
            bytes.Add(reader.GetByte());
        return [.. bytes];
    }

    public override void Write(Utf8JsonWriter writer, byte[] value, JsonSerializerOptions options)
    {
        writer.WriteStartArray();
        foreach (var b in value) writer.WriteNumberValue(b);
        writer.WriteEndArray();
    }
}
