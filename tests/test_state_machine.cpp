#include "catch.hpp"
#include "core/StateMachineHarness.h"

#include <set>
#include <string>
#include <utility>
#include <vector>

using namespace supercopy;

TEST_CASE("StateMachine Valid Lifecycle Transitions", "[StateMachine]") {
    StateMachineHarness sm;
    REQUIRE(sm.GetCurrentState() == EngineState::Idle);

    std::vector<std::pair<EngineState, EngineState>> transitions;
    sm.SetStateChangeCallback([&](EngineState oldS, EngineState newS) {
        transitions.emplace_back(oldS, newS);
    });

    SECTION("Normal complete lifecycle") {
        REQUIRE(sm.TransitionTo(EngineState::Scanning));
        REQUIRE(sm.TransitionTo(EngineState::Queued));
        REQUIRE(sm.TransitionTo(EngineState::Copying));
        REQUIRE(sm.TransitionTo(EngineState::Paused));
        REQUIRE(sm.TransitionTo(EngineState::Copying));
        REQUIRE(sm.TransitionTo(EngineState::Completed));
        REQUIRE(sm.TransitionTo(EngineState::Idle));

        REQUIRE(transitions.size() == 7);
        REQUIRE(transitions[0] == std::make_pair(EngineState::Idle, EngineState::Scanning));
        REQUIRE(transitions[2] == std::make_pair(EngineState::Queued, EngineState::Copying));
        REQUIRE(transitions[3] == std::make_pair(EngineState::Copying, EngineState::Paused));
        REQUIRE(transitions[5] == std::make_pair(EngineState::Copying, EngineState::Completed));
    }

    SECTION("Conflict wait flow") {
        REQUIRE(sm.TransitionTo(EngineState::Queued));
        REQUIRE(sm.TransitionTo(EngineState::Copying));
        REQUIRE(sm.TransitionTo(EngineState::ConflictWait));
        REQUIRE(sm.TransitionTo(EngineState::Copying));
        REQUIRE(sm.TransitionTo(EngineState::Completed));
    }

    SECTION("Cancel flow") {
        REQUIRE(sm.TransitionTo(EngineState::Queued));
        REQUIRE(sm.TransitionTo(EngineState::Copying));
        REQUIRE(sm.TransitionTo(EngineState::Cancelled));
        REQUIRE(sm.GetCurrentState() == EngineState::Cancelled);
        REQUIRE(sm.TransitionTo(EngineState::Idle));
    }
}

TEST_CASE("StateMachine Invalid Transitions Rejection", "[StateMachine]") {
    StateMachineHarness sm;

    SECTION("Cannot pause when idle") {
        REQUIRE_FALSE(sm.TransitionTo(EngineState::Paused));
        REQUIRE(sm.GetCurrentState() == EngineState::Idle);
    }

    SECTION("Cannot transition directly from scanning to completed") {
        REQUIRE(sm.TransitionTo(EngineState::Scanning));
        REQUIRE_FALSE(sm.TransitionTo(EngineState::Completed));
        REQUIRE(sm.GetCurrentState() == EngineState::Scanning);
    }

    SECTION("Cannot copy from completed without reset") {
        REQUIRE(sm.TransitionTo(EngineState::Queued));
        REQUIRE(sm.TransitionTo(EngineState::Copying));
        REQUIRE(sm.TransitionTo(EngineState::Completed));
        REQUIRE_FALSE(sm.TransitionTo(EngineState::Copying));
    }
}

TEST_CASE("StateMachine String Representation", "[StateMachine]") {
    REQUIRE(std::wstring(StateMachineHarness::StateToString(EngineState::Idle)) == L"Idle");
    REQUIRE(std::wstring(StateMachineHarness::StateToString(EngineState::Copying)) == L"Copying");
    REQUIRE(std::wstring(StateMachineHarness::StateToString(EngineState::Paused)) == L"Paused");
    REQUIRE(std::wstring(StateMachineHarness::StateToString(EngineState::ConflictWait)) == L"ConflictWait");
    REQUIRE(std::wstring(StateMachineHarness::StateToString(EngineState::Completed)) == L"Completed");
    REQUIRE(std::wstring(StateMachineHarness::StateToString(EngineState::Cancelled)) == L"Cancelled");
    REQUIRE(std::wstring(StateMachineHarness::StateToString(EngineState::Failed)) == L"Failed");
    REQUIRE(std::wstring(StateMachineHarness::StateToString(EngineState::Scanning)) == L"Scanning");
    REQUIRE(std::wstring(StateMachineHarness::StateToString(EngineState::Queued)) == L"Queued");
}

TEST_CASE("StateMachine Full Transition Table Completeness", "[StateMachine]") {
    // Every EngineState value is part of the enumeration and round-trips through ToString.
    const std::vector<EngineState> states = {
        EngineState::Idle,
        EngineState::Scanning,
        EngineState::Queued,
        EngineState::Copying,
        EngineState::Paused,
        EngineState::ConflictWait,
        EngineState::Completed,
        EngineState::Cancelled,
        EngineState::Failed
    };

    // Exactly the valid transitions of the state machine contract; a state may always
    // transition to itself (no-op). Every row and every column must be exercised.
    const std::vector<std::pair<EngineState, EngineState>> validTransitions = {
        { EngineState::Idle,         EngineState::Scanning },
        { EngineState::Idle,         EngineState::Queued },
        { EngineState::Scanning,     EngineState::Queued },
        { EngineState::Scanning,     EngineState::Cancelled },
        { EngineState::Scanning,     EngineState::Failed },
        { EngineState::Queued,       EngineState::Copying },
        { EngineState::Queued,       EngineState::Cancelled },
        { EngineState::Copying,      EngineState::Paused },
        { EngineState::Copying,      EngineState::ConflictWait },
        { EngineState::Copying,      EngineState::Completed },
        { EngineState::Copying,      EngineState::Cancelled },
        { EngineState::Copying,      EngineState::Failed },
        { EngineState::Paused,       EngineState::Copying },
        { EngineState::Paused,       EngineState::Cancelled },
        { EngineState::ConflictWait, EngineState::Copying },
        { EngineState::ConflictWait, EngineState::Cancelled },
        { EngineState::ConflictWait, EngineState::Failed },
        { EngineState::Completed,    EngineState::Idle },
        { EngineState::Cancelled,    EngineState::Idle },
        { EngineState::Failed,       EngineState::Idle }
    };

    const auto contains = [&validTransitions](EngineState from, EngineState to) {
        for (const auto& pair : validTransitions) {
            if (pair.first == from && pair.second == to) {
                return true;
            }
        }
        return false;
    };

    // 1. Exhaustive 9x9 table check: every allowed transition is accepted and every other
    //    transition (including the self-loop exception) is rejected.
    for (size_t fromIndex = 0; fromIndex < states.size(); ++fromIndex) {
        for (size_t toIndex = 0; toIndex < states.size(); ++toIndex) {
            const EngineState from = states[fromIndex];
            const EngineState to = states[toIndex];
            const bool expected = (from == to) || contains(from, to);
            INFO("from index " << fromIndex << " to index " << toIndex);
            REQUIRE(StateMachineHarness::CanTransition(from, to) == expected);
        }
    }

    // 2. Every state is reachable from Idle through valid transitions (BFS over the table).
    std::set<EngineState> reachable;
    reachable.insert(EngineState::Idle);
    bool grew = true;
    while (grew) {
        grew = false;
        for (EngineState from : reachable) {
            for (EngineState to : states) {
                if (StateMachineHarness::CanTransition(from, to) && from != to &&
                    reachable.count(to) == 0) {
                    reachable.insert(to);
                    grew = true;
                }
            }
        }
    }
    for (size_t index = 0; index < states.size(); ++index) {
        INFO("state index " << index);
        REQUIRE(reachable.count(states[index]) == 1);
    }

    // 3. Every state has at least one outgoing transition (no dead state).
    for (size_t index = 0; index < states.size(); ++index) {
        bool hasOutgoing = false;
        for (size_t toIndex = 0; toIndex < states.size(); ++toIndex) {
            if (toIndex != index &&
                StateMachineHarness::CanTransition(states[index], states[toIndex])) {
                hasOutgoing = true;
                break;
            }
        }
        INFO("state index " << index);
        REQUIRE(hasOutgoing);
    }

    // 4. Every state has a non-placeholder string representation (UI logging contract).
    for (size_t index = 0; index < states.size(); ++index) {
        INFO("state index " << index);
        REQUIRE(std::wstring(StateMachineHarness::StateToString(states[index])) != L"Unknown");
    }
}
