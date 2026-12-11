using System.Net;

namespace Stowpot;

/// <summary>Represents an HTTP error response from Stowpot.</summary>
public sealed class StowpotException : Exception
{
    internal StowpotException(HttpStatusCode status, string? code, string? field, string? message)
        : base(message ?? $"Stowpot returned HTTP {(int)status}.")
    {
        Status = status;
        Code = code;
        Field = field;
    }

    public HttpStatusCode Status { get; }
    public string? Code { get; }
    public string? Field { get; }
}
