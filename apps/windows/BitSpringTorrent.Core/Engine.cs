using System.Runtime.InteropServices;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization.Metadata;

namespace BitSpringTorrent.Core;

/// <summary>What went wrong in the engine, in its words: "adding the torrent: ...".</summary>
public sealed class EngineError(string message) : Exception(message);

/// <summary>The engine, by the commands crates/door/src/commands.rs answers: the real one
/// (<see cref="RustBackend"/>) or the stand-in (<see cref="DemoBackend"/>).</summary>
public interface IBackend
{
    /// <summary>Runs a command with its arguments as JSON; the answer as JSON.</summary>
    Task<string> Invoke(string command, string argsJson);

    /// <summary>The app is about to quit.</summary>
    void Shutdown();
}

public static class Backends
{
    /// <summary>A command and its answer, typed. <typeparamref name="T"/> must be listed in
    /// <see cref="Wire"/>.</summary>
    public static async Task<T> Call<T>(this IBackend backend, string command, JsonObject? args = null)
    {
        var json = await backend.Invoke(command, args?.ToJsonString() ?? "{}").ConfigureAwait(false);
        try
        {
            var info = (JsonTypeInfo<T>?)Wire.Default.GetTypeInfo(typeof(T))
                ?? throw new EngineError($"{command}: {typeof(T).Name} is not one of the wire's types");
            return JsonSerializer.Deserialize(json, info)!;
        }
        catch (JsonException e)
        {
            throw new EngineError($"{command}: an answer that doesn't fit: {e.Message}");
        }
    }

    /// <summary>A command whose answer is not needed.</summary>
    public static Task Send(this IBackend backend, string command, JsonObject? args = null) =>
        backend.Invoke(command, args?.ToJsonString() ?? "{}");
}

/// <summary>The Rust engine through its C door (crates/door/include/bitspring_torrent.h):
/// bitspring_torrent.dll beside the program on Windows. Elsewhere (the tests on a Mac) the
/// library named by BITSPRING_TORRENT_LIBRARY.</summary>
public sealed partial class RustBackend : IBackend
{
    private const string Library = "bitspring_torrent";

    static RustBackend()
    {
        NativeLibrary.SetDllImportResolver(typeof(RustBackend).Assembly, (name, assembly, path) =>
        {
            if (name == Library && Environment.GetEnvironmentVariable("BITSPRING_TORRENT_LIBRARY") is { Length: > 0 } file)
                return NativeLibrary.Load(file);
            return IntPtr.Zero;
        });
    }

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    private static partial IntPtr bst_start(string stateDir, string? downloadDir);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    private static partial IntPtr bst_invoke(string command, string? argsJson, [MarshalAs(UnmanagedType.U1)] out bool ok);

    [LibraryImport(Library)]
    private static partial void bst_free(IntPtr json);

    [LibraryImport(Library)]
    private static partial void bst_shutdown();

    private RustBackend() { }

    /// <summary>Starts the engine: once per process. <paramref name="state"/>: settings, the
    /// list and resume data; <paramref name="downloads"/>: where downloads go on a first start.</summary>
    public static RustBackend Start(string state, string? downloads)
    {
        var error = bst_start(state, downloads);
        if (error != IntPtr.Zero) throw new EngineError(Message(Take(error)));
        return new RustBackend();
    }

    /// <summary>Runs on the thread pool: a call blocks until the command is done, which may
    /// take long (a magnet link's description, a move to another disk).</summary>
    public Task<string> Invoke(string command, string argsJson) => Task.Run(() =>
    {
        var answer = Take(bst_invoke(command, argsJson, out var ok));
        return ok ? answer : throw new EngineError(Message(answer));
    });

    public void Shutdown() => bst_shutdown();

    /// <summary>A string the door returned, given back to it.</summary>
    private static string Take(IntPtr pointer)
    {
        try { return Marshal.PtrToStringUTF8(pointer) ?? ""; }
        finally { bst_free(pointer); }
    }

    /// <summary>An error the door returned (a JSON string), as text.</summary>
    internal static string Message(string json)
    {
        try { return JsonSerializer.Deserialize(json, Wire.Default.String) ?? json; }
        catch (JsonException) { return json; }
    }
}

/// <summary>No engine: it could not be started (the DLL missing, its state unreadable). The
/// window comes up empty, and whatever is asked of it answers why, rather than the stand-in's
/// torrents seeming to take a real link.</summary>
public sealed class UnavailableBackend(string why) : IBackend
{
    private static readonly string Empty = System.Text.Json.JsonSerializer.Serialize(new Snapshot(), Wire.Default.Snapshot);

    public Task<string> Invoke(string command, string argsJson) =>
        command == "snapshot" ? Task.FromResult(Empty) : Task.FromException<string>(new EngineError(why));

    public void Shutdown() { }
}
