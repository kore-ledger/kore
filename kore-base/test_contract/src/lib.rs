//

use serde::{Serialize, Deserialize};
use kore_contract_sdk as sdk;

/// Define the state of the contract. 
#[derive(Serialize, Deserialize, Clone)]
struct State {
    pub counter: u32,
}

/// Define the events that can be emitted by the contract.
#[derive(Serialize, Deserialize, Clone)]
enum Event {
    Incremented,
    Decremented,
}

#[unsafe(no_mangle)]
pub unsafe fn main_function(state_ptr: i32, init_state_ptr: i32, event_ptr: i32, is_owner: i32) -> u32 {
  sdk::execute_contract(state_ptr, init_state_ptr, event_ptr, is_owner, contract_logic)
}

#[unsafe(no_mangle)]
pub unsafe fn init_check_function(state_ptr: i32) -> u32 {
  sdk::check_init_data(state_ptr, init_logic)
}

fn init_logic(
  _state: &State,
  contract_result: &mut sdk::ContractInitCheck,
) {
  contract_result.success = true;
}

fn contract_logic(
  context: &sdk::Context<Event>,
  contract_result: &mut sdk::ContractResult<State>,
) {
    let state = &mut contract_result.state;
    match context.event {
        Event::Incremented => state.counter += 1,
        Event::Decremented => {
            if state.counter == 0 {
                contract_result.success = false;
                contract_result.error = "Counter cannot be decremented below zero.".to_owned();
                return;
            }
            state.counter -= 1
        },
    }

    contract_result.success = true;
}
