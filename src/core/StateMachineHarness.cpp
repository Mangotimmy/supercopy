#include "StateMachineHarness.h"

namespace supercopy {

StateMachineHarness::StateMachineHarness()
    : m_currentState(EngineState::Idle) {}

StateMachineHarness::StateMachineHarness(EngineState initialState)
    : m_currentState(initialState) {}

EngineState StateMachineHarness::GetCurrentState() const {
    std::lock_guard<std::mutex> lock(m_mutex);
    return m_currentState;
}

bool StateMachineHarness::CanTransition(EngineState from, EngineState to) {
    if (from == to) {
        return true;
    }

    switch (from) {
    case EngineState::Idle:
        return (to == EngineState::Scanning || to == EngineState::Queued);

    case EngineState::Scanning:
        return (to == EngineState::Queued ||
                to == EngineState::Cancelled ||
                to == EngineState::Failed);

    case EngineState::Queued:
        return (to == EngineState::Copying ||
                to == EngineState::Cancelled);

    case EngineState::Copying:
        return (to == EngineState::Paused ||
                to == EngineState::ConflictWait ||
                to == EngineState::Completed ||
                to == EngineState::Cancelled ||
                to == EngineState::Failed);

    case EngineState::Paused:
        return (to == EngineState::Copying ||
                to == EngineState::Cancelled);

    case EngineState::ConflictWait:
        return (to == EngineState::Copying ||
                to == EngineState::Cancelled ||
                to == EngineState::Failed);

    case EngineState::Completed:
    case EngineState::Cancelled:
    case EngineState::Failed:
        return (to == EngineState::Idle);
    }

    return false;
}

bool StateMachineHarness::TransitionTo(EngineState newState) {
    EngineState oldState;
    StateChangeCallback cb;

    {
        std::lock_guard<std::mutex> lock(m_mutex);
        if (!CanTransition(m_currentState, newState)) {
            return false;
        }
        if (m_currentState == newState) {
            return true;
        }
        oldState = m_currentState;
        m_currentState = newState;
        cb = m_callback;
    }

    // Deadlock prevention: invoke callback outside lock
    if (cb) {
        cb(oldState, newState);
    }

    return true;
}

void StateMachineHarness::Reset() {
    EngineState oldState;
    StateChangeCallback cb;

    {
        std::lock_guard<std::mutex> lock(m_mutex);
        oldState = m_currentState;
        m_currentState = EngineState::Idle;
        cb = m_callback;
    }

    if (cb && oldState != EngineState::Idle) {
        cb(oldState, EngineState::Idle);
    }
}

void StateMachineHarness::SetStateChangeCallback(StateChangeCallback callback) {
    std::lock_guard<std::mutex> lock(m_mutex);
    m_callback = std::move(callback);
}

const wchar_t* StateMachineHarness::StateToString(EngineState state) {
    switch (state) {
    case EngineState::Idle:         return L"Idle";
    case EngineState::Scanning:     return L"Scanning";
    case EngineState::Queued:       return L"Queued";
    case EngineState::Copying:      return L"Copying";
    case EngineState::Paused:       return L"Paused";
    case EngineState::ConflictWait: return L"ConflictWait";
    case EngineState::Completed:    return L"Completed";
    case EngineState::Cancelled:    return L"Cancelled";
    case EngineState::Failed:       return L"Failed";
    default:                        return L"Unknown";
    }
}

} // namespace supercopy
