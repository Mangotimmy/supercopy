#include "Updater.h"

#include "Common.h"
#include "PathUtils.h"

#include <bcrypt.h>
#include <winhttp.h>

#include <algorithm>
#include <cctype>
#include <chrono>
#include <cstdint>
#include <cstring>
#include <cwchar>
#include <string>
#include <vector>

namespace supercopy {
namespace {

constexpr int kTimeoutMs = 3000;
constexpr size_t kMaxBodyBytes = 2ull * 1024ull * 1024ull;
constexpr size_t kMaxDownloadBytes = 128ull * 1024ull * 1024ull;

struct InternetHandle {
    HINTERNET handle = nullptr;
    InternetHandle() = default;
    explicit InternetHandle(HINTERNET value) : handle(value) {}
    ~InternetHandle() {
        if (handle != nullptr) {
            WinHttpCloseHandle(handle);
        }
    }
    InternetHandle(const InternetHandle&) = delete;
    InternetHandle& operator=(const InternetHandle&) = delete;
    InternetHandle(InternetHandle&& other) noexcept : handle(other.handle) {
        other.handle = nullptr;
    }
    InternetHandle& operator=(InternetHandle&& other) noexcept {
        if (this != &other) {
            if (handle != nullptr) {
                WinHttpCloseHandle(handle);
            }
            handle = other.handle;
            other.handle = nullptr;
        }
        return *this;
    }
};

std::string ToLowerAscii(std::string value) {
    for (char& character : value) {
        character = static_cast<char>(std::tolower(static_cast<unsigned char>(character)));
    }
    return value;
}

bool ParseJsonStringAt(const std::string& json, size_t quotePos, std::string& out) {
    if (quotePos >= json.size() || json[quotePos] != '"') {
        return false;
    }
    out.clear();
    size_t pos = quotePos + 1;
    while (pos < json.size()) {
        const char current = json[pos++];
        if (current == '"') {
            return true;
        }
        if (current != '\\') {
            out.push_back(current);
            continue;
        }
        if (pos >= json.size()) {
            return false;
        }
        const char escape = json[pos++];
        switch (escape) {
        case '"': out.push_back('"'); break;
        case '\\': out.push_back('\\'); break;
        case '/': out.push_back('/'); break;
        case 'b': out.push_back('\b'); break;
        case 'f': out.push_back('\f'); break;
        case 'n': out.push_back('\n'); break;
        case 'r': out.push_back('\r'); break;
        case 't': out.push_back('\t'); break;
        case 'u': {
            // Releases never put non-ASCII version/url data in these fields; keep the escape
            // rather than mis-decoding it.
            if (pos + 4 > json.size()) {
                return false;
            }
            pos += 4;
            out.push_back('?');
            break;
        }
        default: return false;
        }
    }
    return false;
}

bool FindJsonString(const std::string& json, const char* key, std::string& out,
                    size_t startPos = 0) {
    const std::string needle = std::string("\"") + key + "\"";
    size_t pos = json.find(needle, startPos);
    if (pos == std::string::npos) {
        return false;
    }
    pos = json.find(':', pos + needle.size());
    if (pos == std::string::npos) {
        return false;
    }
    ++pos;
    while (pos < json.size() &&
           (json[pos] == ' ' || json[pos] == '\t' || json[pos] == '\r' || json[pos] == '\n')) {
        ++pos;
    }
    return ParseJsonStringAt(json, pos, out);
}

size_t FindMatchingBrace(const std::string& json, size_t openPos) {
    int depth = 0;
    bool inString = false;
    bool escaped = false;
    for (size_t pos = openPos; pos < json.size(); ++pos) {
        const char current = json[pos];
        if (inString) {
            if (escaped) {
                escaped = false;
            } else if (current == '\\') {
                escaped = true;
            } else if (current == '"') {
                inString = false;
            }
            continue;
        }
        if (current == '"') {
            inString = true;
        } else if (current == '{') {
            ++depth;
        } else if (current == '}') {
            --depth;
            if (depth == 0) {
                return pos;
            }
        }
    }
    return std::string::npos;
}

struct SemVer {
    int major = 0;
    int minor = 0;
    int patch = 0;
    std::vector<std::wstring> prerelease;
};

bool ParseSemVer(const std::wstring& text, SemVer& out) {
    std::wstring value = text;
    while (!value.empty() && (value.back() == L' ' || value.back() == L'\t')) {
        value.pop_back();
    }
    if (!value.empty() && (value[0] == L'v' || value[0] == L'V')) {
        value.erase(0, 1);
    }
    if (value.empty()) {
        return false;
    }
    // Strip build metadata ("+...").
    const size_t plus = value.find(L'+');
    if (plus != std::wstring::npos) {
        value.erase(plus);
    }
    const size_t dash = value.find(L'-');
    std::wstring core = value;
    if (dash != std::wstring::npos) {
        core = value.substr(0, dash);
        const std::wstring pre = value.substr(dash + 1);
        size_t start = 0;
        while (start <= pre.size()) {
            const size_t dot = pre.find(L'.', start);
            const std::wstring identifier =
                dot == std::wstring::npos ? pre.substr(start) : pre.substr(start, dot - start);
            if (identifier.empty()) {
                return false;
            }
            out.prerelease.push_back(identifier);
            if (dot == std::wstring::npos) {
                break;
            }
            start = dot + 1;
        }
    }

    int* components[3] = { &out.major, &out.minor, &out.patch };
    size_t pos = 0;
    for (int index = 0; index < 3; ++index) {
        if (pos >= core.size() || core[pos] < L'0' || core[pos] > L'9') {
            return index > 0; // tolerate "1" / "1.2"
        }
        int valueNumber = 0;
        int digits = 0;
        while (pos < core.size() && core[pos] >= L'0' && core[pos] <= L'9') {
            valueNumber = valueNumber * 10 + static_cast<int>(core[pos] - L'0');
            ++pos;
            if (++digits > 9) {
                return false;
            }
        }
        *components[index] = valueNumber;
        if (pos < core.size()) {
            if (core[pos] != L'.') {
                return false;
            }
            ++pos;
        }
    }
    return true;
}

int CompareIdentifiers(const std::wstring& left, const std::wstring& right) {
    const bool leftNumeric = !left.empty() &&
                             std::all_of(left.begin(), left.end(),
                                         [](wchar_t c) { return c >= L'0' && c <= L'9'; });
    const bool rightNumeric = !right.empty() &&
                              std::all_of(right.begin(), right.end(),
                                          [](wchar_t c) { return c >= L'0' && c <= L'9'; });
    if (leftNumeric && rightNumeric) {
        const unsigned long long a = std::wcstoull(left.c_str(), nullptr, 10);
        const unsigned long long b = std::wcstoull(right.c_str(), nullptr, 10);
        if (a < b) return -1;
        if (a > b) return 1;
        return 0;
    }
    if (leftNumeric) return -1;   // numeric identifiers sort before alphanumeric ones
    if (rightNumeric) return 1;
    const int compare = left.compare(right);
    return compare < 0 ? -1 : (compare > 0 ? 1 : 0);
}

bool IsHttpsUrl(const std::wstring& url) {
    return url.compare(0, 8, L"https://") == 0;
}

bool CrackUrl(const std::wstring& url, std::wstring& host, std::wstring& path,
              INTERNET_PORT& port) {
    URL_COMPONENTS components{};
    components.dwStructSize = sizeof(components);
    components.dwHostNameLength = static_cast<DWORD>(-1);
    components.dwUrlPathLength = static_cast<DWORD>(-1);
    components.dwExtraInfoLength = static_cast<DWORD>(-1);
    if (WinHttpCrackUrl(url.c_str(), static_cast<DWORD>(url.size()), 0, &components) == FALSE) {
        return false;
    }
    if (components.nScheme != INTERNET_SCHEME_HTTPS) {
        return false;
    }
    host.assign(components.lpszHostName, components.dwHostNameLength);
    path.assign(components.lpszUrlPath, components.dwUrlPathLength);
    if (components.dwExtraInfoLength > 0) {
        path.append(components.lpszExtraInfo, components.dwExtraInfoLength);
    }
    port = components.nPort;
    return !host.empty();
}

bool OpenSession(const std::wstring& host, INTERNET_PORT port, InternetHandle& session,
                 InternetHandle& connect, std::wstring& error) {
    session = InternetHandle(WinHttpOpen(L"SuperCopy/1.0", WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                                         WINHTTP_NO_PROXY_NAME, WINHTTP_NO_PROXY_BYPASS, 0));
    if (!session.handle) {
        error = L"updater: cannot initialize WinHTTP.";
        return false;
    }
    WinHttpSetTimeouts(session.handle, kTimeoutMs, kTimeoutMs, kTimeoutMs, kTimeoutMs);
    connect = InternetHandle(WinHttpConnect(session.handle, host.c_str(), port, 0));
    if (!connect.handle) {
        error = L"updater: cannot connect to the update server.";
        return false;
    }
    return true;
}

constexpr int kTotalDeadlineMs = 15000;

bool HttpGet(const std::wstring& url, bool download, const std::wstring& destPath,
             std::string& body, std::wstring& error, UpdaterCancel* cancel) {
    const auto deadline = std::chrono::steady_clock::now() +
                          std::chrono::milliseconds(kTotalDeadlineMs);
    const auto deadlineExceeded = [&deadline]() {
        return std::chrono::steady_clock::now() >= deadline;
    };
    const auto cancelled = [cancel]() {
        return cancel != nullptr && cancel->stop.load(std::memory_order_acquire);
    };
    if (cancelled()) {
        error = L"updater: cancelled.";
        return false;
    }
    if (!IsHttpsUrl(url)) {
        error = L"updater: only HTTPS URLs are supported.";
        return false;
    }
    InternetHandle session;
    InternetHandle connect;
    std::wstring host;
    std::wstring path;
    INTERNET_PORT port = 0;
    if (!CrackUrl(url, host, path, port)) {
        error = L"updater: only HTTPS URLs are supported.";
        return false;
    }
    if (!OpenSession(host, port, session, connect, error)) {
        return false;
    }

    InternetHandle request(WinHttpOpenRequest(connect.handle, L"GET", path.c_str(), nullptr,
                                              WINHTTP_NO_REFERER,
                                              WINHTTP_DEFAULT_ACCEPT_TYPES,
                                              WINHTTP_FLAG_SECURE));
    if (!request.handle) {
        error = L"updater: cannot create the HTTP request.";
        return false;
    }
    if (cancel != nullptr) {
        cancel->request.store(request.handle, std::memory_order_release);
    }
    struct RequestPublishGuard {
        UpdaterCancel* cancel = nullptr;
        ~RequestPublishGuard() {
            if (cancel != nullptr) {
                cancel->request.store(nullptr, std::memory_order_release);
            }
        }
    } publishGuard{ cancel };
    const std::wstring headers = L"User-Agent: SuperCopy/1.0\r\nAccept: application/json\r\n";
    if (cancelled() || deadlineExceeded()) {
        error = cancelled() ? L"updater: cancelled." : L"updater: request timed out.";
        return false;
    }
    if (WinHttpSendRequest(request.handle, headers.c_str(), static_cast<DWORD>(-1),
                           WINHTTP_NO_REQUEST_DATA, 0, 0, 0) == FALSE ||
        WinHttpReceiveResponse(request.handle, nullptr) == FALSE) {
        error = L"updater: the update server did not respond.";
        return false;
    }
    DWORD statusCode = 0;
    DWORD size = sizeof(statusCode);
    WinHttpQueryHeaders(request.handle,
                        WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                        WINHTTP_HEADER_NAME_BY_INDEX, &statusCode, &size, WINHTTP_NO_HEADER_INDEX);
    if (statusCode < 200 || statusCode >= 300) {
        error = L"updater: the update server returned HTTP " + std::to_wstring(statusCode) + L".";
        return false;
    }

    ScopedHandle file;
    if (download) {
        const std::wstring directory = PathUtils::GetParentDirectory(destPath);
        if (!directory.empty() && !PathUtils::EnsureDirectoryExists(directory)) {
            error = L"updater: cannot create the download directory.";
            return false;
        }
        file.Reset(CreateFileW(PathUtils::ToExtendedPath(destPath).c_str(), GENERIC_WRITE, 0,
                               nullptr, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr));
        if (!file.IsValid()) {
            error = L"updater: cannot create the download file.";
            return false;
        }
    }

    std::vector<char> buffer(64 * 1024);
    size_t total = 0;
    const size_t limit = download ? kMaxDownloadBytes : kMaxBodyBytes;
    for (;;) {
        if (cancelled()) {
            error = L"updater: cancelled.";
            return false;
        }
        if (deadlineExceeded()) {
            error = L"updater: request timed out.";
            return false;
        }
        DWORD available = 0;
        if (WinHttpQueryDataAvailable(request.handle, &available) == FALSE) {
            error = L"updater: download interrupted.";
            return false;
        }
        if (available == 0) {
            break;
        }
        const DWORD chunk = std::min<DWORD>(available, static_cast<DWORD>(buffer.size()));
        DWORD read = 0;
        if (WinHttpReadData(request.handle, buffer.data(), chunk, &read) == FALSE) {
            error = L"updater: download interrupted.";
            return false;
        }
        if (read == 0) {
            break;
        }
        total += read;
        if (total > limit) {
            error = L"updater: update payload is too large.";
            return false;
        }
        if (download) {
            DWORD written = 0;
            if (WriteFile(file.Get(), buffer.data(), read, &written, nullptr) == FALSE ||
                written != read) {
                error = L"updater: cannot write the downloaded update.";
                return false;
            }
        } else {
            body.append(buffer.data(), read);
        }
    }
    return true;
}

} // namespace

std::wstring Updater::GetCurrentVersion() {
    return kCurrentVersion;
}

std::wstring Updater::VersionFromTag(const std::wstring& tag) {
    if (!tag.empty() && (tag[0] == L'v' || tag[0] == L'V')) {
        return tag.substr(1);
    }
    return tag;
}

bool Updater::ParseLatestReleaseJson(const std::string& json, std::wstring& tag,
                                     std::wstring& assetName, std::wstring& assetUrl) {
    tag.clear();
    assetName.clear();
    assetUrl.clear();
    std::string tagValue;
    if (!FindJsonString(json, "tag_name", tagValue)) {
        return false;
    }
    std::wstring wideTag;
    if (MultiByteToWideChar(CP_UTF8, 0, tagValue.data(), static_cast<int>(tagValue.size()),
                            nullptr, 0) <= 0) {
        return false;
    }
    const int tagLength = MultiByteToWideChar(CP_UTF8, 0, tagValue.data(),
                                             static_cast<int>(tagValue.size()), nullptr, 0);
    wideTag.resize(static_cast<size_t>(tagLength));
    MultiByteToWideChar(CP_UTF8, 0, tagValue.data(), static_cast<int>(tagValue.size()),
                        wideTag.data(), tagLength);

    size_t assetsPos = json.find("\"assets\"");
    if (assetsPos != std::string::npos) {
        assetsPos = json.find('[', assetsPos);
    }
    std::string bestName;
    std::string bestUrl;
    if (assetsPos != std::string::npos) {
        size_t pos = assetsPos + 1;
        while (pos < json.size()) {
            const size_t openBrace = json.find('{', pos);
            if (openBrace == std::string::npos) {
                break;
            }
            const size_t closeBrace = FindMatchingBrace(json, openBrace);
            if (closeBrace == std::string::npos) {
                break;
            }
            const std::string object = json.substr(openBrace, closeBrace - openBrace + 1);
            std::string name;
            std::string url;
            if (FindJsonString(object, "name", name) &&
                FindJsonString(object, "browser_download_url", url)) {
                const std::string lowerName = ToLowerAscii(name);
                const bool isExe = lowerName.size() > 4 &&
                                   lowerName.compare(lowerName.size() - 4, 4, ".exe") == 0;
                if (isExe && lowerName.find("supercopy") != std::string::npos) {
                    bestName = name;
                    bestUrl = url;
                    break;
                }
            }
            pos = closeBrace + 1;
        }
        if (bestUrl.empty()) {
            // Fall back to the first .exe asset.
            pos = assetsPos + 1;
            while (pos < json.size()) {
                const size_t openBrace = json.find('{', pos);
                if (openBrace == std::string::npos) {
                    break;
                }
                const size_t closeBrace = FindMatchingBrace(json, openBrace);
                if (closeBrace == std::string::npos) {
                    break;
                }
                const std::string object = json.substr(openBrace, closeBrace - openBrace + 1);
                std::string name;
                std::string url;
                if (FindJsonString(object, "name", name) &&
                    FindJsonString(object, "browser_download_url", url)) {
                    const std::string lowerName = ToLowerAscii(name);
                    if (lowerName.size() > 4 &&
                        lowerName.compare(lowerName.size() - 4, 4, ".exe") == 0) {
                        bestName = name;
                        bestUrl = url;
                        break;
                    }
                }
                pos = closeBrace + 1;
            }
        }
    }
    if (bestName.empty() || bestUrl.empty()) {
        return false;
    }
    std::wstring wideName;
    std::wstring wideUrl;
    const auto convert = [](const std::string& value, std::wstring& out) -> bool {
        const int length = MultiByteToWideChar(CP_UTF8, 0, value.data(),
                                               static_cast<int>(value.size()), nullptr, 0);
        if (length <= 0) {
            return false;
        }
        out.resize(static_cast<size_t>(length));
        return MultiByteToWideChar(CP_UTF8, 0, value.data(), static_cast<int>(value.size()),
                                   out.data(), length) == length;
    };
    if (!convert(bestName, wideName) || !convert(bestUrl, wideUrl)) {
        return false;
    }
    tag = std::move(wideTag);
    assetName = std::move(wideName);
    assetUrl = std::move(wideUrl);
    return true;
}

bool Updater::IsNewerVersion(const std::wstring& latest, const std::wstring& current) {
    SemVer latestVersion;
    SemVer currentVersion;
    if (!ParseSemVer(latest, latestVersion) || !ParseSemVer(current, currentVersion)) {
        return false;
    }
    if (latestVersion.major != currentVersion.major) {
        return latestVersion.major > currentVersion.major;
    }
    if (latestVersion.minor != currentVersion.minor) {
        return latestVersion.minor > currentVersion.minor;
    }
    if (latestVersion.patch != currentVersion.patch) {
        return latestVersion.patch > currentVersion.patch;
    }
    if (latestVersion.prerelease.empty() && currentVersion.prerelease.empty()) {
        return false;
    }
    if (latestVersion.prerelease.empty()) {
        return true; // stable is newer than any prerelease of the same core
    }
    if (currentVersion.prerelease.empty()) {
        return false;
    }
    const size_t count = std::min(latestVersion.prerelease.size(),
                                  currentVersion.prerelease.size());
    for (size_t index = 0; index < count; ++index) {
        const int compare = CompareIdentifiers(latestVersion.prerelease[index],
                                               currentVersion.prerelease[index]);
        if (compare != 0) {
            return compare > 0;
        }
    }
    return latestVersion.prerelease.size() > currentVersion.prerelease.size();
}

bool Updater::VerifySha256(const std::wstring& filePath, const std::wstring& expectedHex) {
    if (expectedHex.size() != 64) {
        return false;
    }
    uint8_t expected[32] = { 0 };
    for (size_t index = 0; index < 32; ++index) {
        const auto hexValue = [](wchar_t character) -> int {
            if (character >= L'0' && character <= L'9') return static_cast<int>(character - L'0');
            if (character >= L'a' && character <= L'f') return static_cast<int>(character - L'a') + 10;
            if (character >= L'A' && character <= L'F') return static_cast<int>(character - L'A') + 10;
            return -1;
        };
        const int high = hexValue(expectedHex[index * 2]);
        const int low = hexValue(expectedHex[index * 2 + 1]);
        if (high < 0 || low < 0) {
            return false;
        }
        expected[index] = static_cast<uint8_t>((high << 4) | low);
    }

    ScopedHandle file(CreateFileW(PathUtils::ToExtendedPath(filePath).c_str(), GENERIC_READ,
                                  FILE_SHARE_READ, nullptr, OPEN_EXISTING,
                                  FILE_FLAG_SEQUENTIAL_SCAN, nullptr));
    if (!file.IsValid()) {
        return false;
    }
    BCRYPT_ALG_HANDLE algorithm = nullptr;
    if (!BCRYPT_SUCCESS(BCryptOpenAlgorithmProvider(&algorithm, BCRYPT_SHA256_ALGORITHM, nullptr,
                                                    0))) {
        return false;
    }
    BCRYPT_HASH_HANDLE hash = nullptr;
    bool ok = BCRYPT_SUCCESS(BCryptCreateHash(algorithm, &hash, nullptr, 0, nullptr, 0, 0));
    std::vector<uint8_t> buffer(64 * 1024);
    while (ok) {
        DWORD read = 0;
        if (ReadFile(file.Get(), buffer.data(), static_cast<DWORD>(buffer.size()), &read,
                     nullptr) == FALSE) {
            ok = false;
            break;
        }
        if (read == 0) {
            break;
        }
        if (!BCRYPT_SUCCESS(BCryptHashData(hash, buffer.data(), read, 0))) {
            ok = false;
            break;
        }
    }
    uint8_t digest[32] = { 0 };
    if (ok) {
        ok = BCRYPT_SUCCESS(BCryptFinishHash(hash, digest, sizeof(digest), 0));
    }
    if (hash != nullptr) {
        BCryptDestroyHash(hash);
    }
    BCryptCloseAlgorithmProvider(algorithm, 0);
    if (!ok) {
        return false;
    }
    uint8_t difference = 0;
    for (size_t index = 0; index < sizeof(digest); ++index) {
        difference |= static_cast<uint8_t>(digest[index] ^ expected[index]);
    }
    return difference == 0;
}

bool Updater::CheckForUpdate(const std::wstring& feedUrl, const std::wstring& currentVersion,
                             UpdateInfo& out, std::wstring& error, UpdaterCancel* cancel) {
    out = UpdateInfo{};
    error.clear();
    if (feedUrl.empty()) {
        error = L"updater: no update feed URL is configured.";
        return false;
    }
    std::string body;
    if (!HttpGet(feedUrl, false, std::wstring(), body, error, cancel)) {
        return false;
    }
    std::wstring tag;
    std::wstring assetName;
    std::wstring assetUrl;
    if (!ParseLatestReleaseJson(body, tag, assetName, assetUrl)) {
        error = L"updater: the update feed response could not be parsed.";
        return false;
    }
    out.checked = true;
    out.latestVersion = VersionFromTag(tag);
    out.assetName = assetName;
    out.assetUrl = assetUrl;
    out.available = IsNewerVersion(out.latestVersion, currentVersion);
    return true;
}

bool Updater::DownloadFile(const std::wstring& url, const std::wstring& destPath,
                           std::wstring& error, UpdaterCancel* cancel) {
    error.clear();
    if (destPath.empty()) {
        error = L"updater: empty download destination.";
        return false;
    }
    std::string ignored;
    return HttpGet(url, true, destPath, ignored, error, cancel);
}

} // namespace supercopy
