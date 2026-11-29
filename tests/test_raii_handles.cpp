#include "catch.hpp"
#include "core/Common.h"

using namespace supercopy;

// Mock COM object to verify ComPtr ref counting
class MockComObject {
public:
    MockComObject(int* refCount) : m_refCount(refCount) {
        if (m_refCount) {
            *m_refCount = 1;
        }
    }

    ULONG AddRef() {
        if (m_refCount) {
            return static_cast<ULONG>(++(*m_refCount));
        }
        return 1;
    }

    ULONG Release() {
        if (m_refCount) {
            ULONG res = static_cast<ULONG>(--(*m_refCount));
            if (res == 0) {
                delete this;
            }
            return res;
        }
        delete this;
        return 0;
    }

    int GetValue() const { return 42; }

private:
    int* m_refCount;
};

TEST_CASE("RAII ScopedHandle behavior", "[RAII]") {
    SECTION("Default constructor is invalid") {
        ScopedHandle h;
        REQUIRE_FALSE(h.IsValid());
        REQUIRE_FALSE(static_cast<bool>(h));
        REQUIRE(h.Get() == INVALID_HANDLE_VALUE);
    }

    SECTION("Explicit constructor with valid handle") {
        HANDLE raw = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        REQUIRE(raw != NULL);
        REQUIRE(raw != INVALID_HANDLE_VALUE);

        {
            ScopedHandle h(raw);
            REQUIRE(h.IsValid());
            REQUIRE(static_cast<bool>(h));
            REQUIRE(h.Get() == raw);
        } // Closed here

        // Attempting to close again should fail with ERROR_INVALID_HANDLE
        REQUIRE_FALSE(CloseHandle(raw));
        REQUIRE(GetLastError() == ERROR_INVALID_HANDLE);
    }

    SECTION("Move semantics transfer ownership") {
        HANDLE raw = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        ScopedHandle h1(raw);
        REQUIRE(h1.IsValid());

        ScopedHandle h2(std::move(h1));
        REQUIRE_FALSE(h1.IsValid());
        REQUIRE(h1.Get() == INVALID_HANDLE_VALUE);
        REQUIRE(h2.IsValid());
        REQUIRE(h2.Get() == raw);

        ScopedHandle h3;
        h3 = std::move(h2);
        REQUIRE_FALSE(h2.IsValid());
        REQUIRE(h3.IsValid());
        REQUIRE(h3.Get() == raw);
    }

    SECTION("Reset closes old handle and stores new") {
        HANDLE raw1 = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        HANDLE raw2 = CreateEventW(nullptr, TRUE, FALSE, nullptr);

        ScopedHandle h(raw1);
        h.Reset(raw2);
        REQUIRE(h.Get() == raw2);

        // raw1 must be closed
        REQUIRE_FALSE(CloseHandle(raw1));
        REQUIRE(GetLastError() == ERROR_INVALID_HANDLE);
    }

    SECTION("Release abandons ownership without closing") {
        HANDLE raw = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        ScopedHandle h(raw);
        HANDLE released = h.Release();
        REQUIRE(released == raw);
        REQUIRE_FALSE(h.IsValid());

        // Should still be open
        REQUIRE(CloseHandle(released));
    }
}

TEST_CASE("RAII ScopedFindHandle behavior", "[RAII]") {
    SECTION("Default constructor is invalid") {
        ScopedFindHandle fh;
        REQUIRE_FALSE(fh.IsValid());
    }

    SECTION("Valid find handle closes on destruction") {
        wchar_t tempPath[MAX_PATH] = { 0 };
        GetTempPathW(MAX_PATH, tempPath);
        std::wstring pattern = std::wstring(tempPath) + L"*";

        // Search handles are not supported by GetHandleInformation (it fails with
        // ERROR_INVALID_HANDLE even for a live find handle), so observe the RAII contract
        // through the process handle count instead. Never call FindClose() twice on the
        // same search handle: that is undefined behaviour (first-chance access violation).
        DWORD handlesBefore = 0;
        REQUIRE(GetProcessHandleCount(GetCurrentProcess(), &handlesBefore) != FALSE);

        WIN32_FIND_DATAW data{};
        HANDLE rawFind = FindFirstFileW(pattern.c_str(), &data);
        if (rawFind != INVALID_HANDLE_VALUE) {
            DWORD handlesDuring = 0;
            REQUIRE(GetProcessHandleCount(GetCurrentProcess(), &handlesDuring) != FALSE);
            REQUIRE(handlesDuring > handlesBefore);

            {
                ScopedFindHandle fh(rawFind);
                REQUIRE(fh.IsValid());
                REQUIRE(fh.Get() == rawFind);
            } // Destructor must close the search handle here.

            DWORD handlesAfter = 0;
            REQUIRE(GetProcessHandleCount(GetCurrentProcess(), &handlesAfter) != FALSE);
            REQUIRE(handlesAfter == handlesBefore);
        }
    }
}

TEST_CASE("RAII ComPtr behavior", "[RAII]") {
    int refCount = 0;
    MockComObject* obj = new MockComObject(&refCount);
    REQUIRE(refCount == 1);

    {
        ComPtr<MockComObject> ptr(obj);
        REQUIRE(refCount == 2);
        REQUIRE(ptr->GetValue() == 42);

        {
            ComPtr<MockComObject> ptr2 = ptr;
            REQUIRE(refCount == 3);
        }
        REQUIRE(refCount == 2);

        ComPtr<MockComObject> ptr3(std::move(ptr));
        REQUIRE(refCount == 2);
        REQUIRE_FALSE(ptr.Get());
        REQUIRE(ptr3.Get() == obj);
    }

    // Now object should have refCount == 1 (from new)
    REQUIRE(refCount == 1);
    obj->Release();
    REQUIRE(refCount == 0);
}
