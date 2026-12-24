// This file is part of Frontier.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// 	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

pub mod meter;
pub mod stack;

use crate::{Config, Weight};
use alloc::vec::Vec;
use ethereum::AuthorizationList;
use fp_evm::{CallInfo, CreateInfo, StateOverride};
use sp_core::{H160, H256, U256};

#[derive(Debug)]
pub struct RunnerError<E: Into<sp_runtime::DispatchError>> {
	pub error: E,
	pub weight: Weight,
}

pub trait Runner<T: Config> {
	type Error: Into<sp_runtime::DispatchError>;

	fn validate(
		source: H160,
		target: Option<H160>,
		input: Vec<u8>,
		value: U256,
		gas_limit: u64,
		max_fee_per_gas: Option<U256>,
		max_priority_fee_per_gas: Option<U256>,
		nonce: Option<U256>,
		access_list: Vec<(H160, Vec<H256>)>,
		authorization_list: Vec<(U256, H160, U256, Option<H160>)>,
		is_transactional: bool,
		weight_limit: Option<Weight>,
		proof_size_base_cost: Option<u64>,
		evm_config: &evm::Config,
	) -> Result<(), RunnerError<Self::Error>>;

	fn call(
		source: H160,
		target: H160,
		input: Vec<u8>,
		value: U256,
		gas_limit: u64,
		max_fee_per_gas: Option<U256>,
		max_priority_fee_per_gas: Option<U256>,
		nonce: Option<U256>,
		access_list: Vec<(H160, Vec<H256>)>,
		authorization_list: AuthorizationList,
		is_transactional: bool,
		validate: bool,
		weight_limit: Option<Weight>,
		proof_size_base_cost: Option<u64>,
		// Per-account full storage replacement (Geth-style `state` override).
		// See [`StateOverride`] for the encoding and semantics.
		state_override: StateOverride,
		config: &evm::Config,
	) -> Result<CallInfo, RunnerError<Self::Error>>;

	/// [`Self::call`] with EIP-7702 authorizations as `(chain_id, address, nonce, authority)`,
	/// for a runtime that checks their authority another way than by the ECDSA signature
	/// `call` recovers it from. An authority of `None` skips the authorization, as an invalid
	/// signature does. The EVM applies them as EIP-7702 does: chain id, nonce, gas, refunds.
	/// With `must_pay`, a call that `FeelessCallFilter` rules feeless pays its fee.
	fn call_with_authorities(
		source: H160,
		target: H160,
		input: Vec<u8>,
		value: U256,
		gas_limit: u64,
		max_fee_per_gas: Option<U256>,
		max_priority_fee_per_gas: Option<U256>,
		nonce: Option<U256>,
		access_list: Vec<(H160, Vec<H256>)>,
		authorization_list: Vec<(U256, H160, U256, Option<H160>)>,
		must_pay: bool,
		is_transactional: bool,
		validate: bool,
		weight_limit: Option<Weight>,
		proof_size_base_cost: Option<u64>,
		state_override: StateOverride,
		config: &evm::Config,
	) -> Result<CallInfo, RunnerError<Self::Error>>;

	fn create(
		source: H160,
		init: Vec<u8>,
		value: U256,
		gas_limit: u64,
		max_fee_per_gas: Option<U256>,
		max_priority_fee_per_gas: Option<U256>,
		nonce: Option<U256>,
		access_list: Vec<(H160, Vec<H256>)>,
		authorization_list: AuthorizationList,
		is_transactional: bool,
		validate: bool,
		weight_limit: Option<Weight>,
		proof_size_base_cost: Option<u64>,
		config: &evm::Config,
	) -> Result<CreateInfo, RunnerError<Self::Error>>;

	fn create2(
		source: H160,
		init: Vec<u8>,
		salt: H256,
		value: U256,
		gas_limit: u64,
		max_fee_per_gas: Option<U256>,
		max_priority_fee_per_gas: Option<U256>,
		nonce: Option<U256>,
		access_list: Vec<(H160, Vec<H256>)>,
		authorization_list: AuthorizationList,
		is_transactional: bool,
		validate: bool,
		weight_limit: Option<Weight>,
		proof_size_base_cost: Option<u64>,
		config: &evm::Config,
	) -> Result<CreateInfo, RunnerError<Self::Error>>;

fn create_force_address(
		source: H160,
		init: Vec<u8>,
		value: U256,
		gas_limit: u64,
		max_fee_per_gas: Option<U256>,
		max_priority_fee_per_gas: Option<U256>,
		nonce: Option<U256>,
		access_list: Vec<(H160, Vec<H256>)>,
		authorization_list: AuthorizationList,
		is_transactional: bool,
		validate: bool,
		weight_limit: Option<Weight>,
		proof_size_base_cost: Option<u64>,
		config: &evm::Config,
		contract_address: H160,
	) -> Result<CreateInfo, RunnerError<Self::Error>>;

	/// Execute a read-only EVM call without incrementing nonce.
	///
	/// This function is designed for view/pure function calls (e.g., Oracle price queries)
	/// that should not modify any state, including the caller's nonce.
	///
	/// # Arguments
	/// * `source` - The caller address (used for context, nonce not modified)
	/// * `target` - The contract to call
	/// * `input` - Encoded function call data
	/// * `gas_limit` - Maximum gas for the call
	/// * `config` - EVM configuration
	///
	/// # Returns
	/// * `Ok(CallInfo)` - Call result with return data
	/// * `Err(RunnerError)` - If the call fails
	fn view_call(
		source: H160,
		target: H160,
		input: Vec<u8>,
		gas_limit: u64,
		config: &evm::Config,
	) -> Result<CallInfo, RunnerError<Self::Error>>;

	/// Execute an EVM call as an internal call without incrementing nonce.
	///
	/// This function is designed for internal operations (e.g., ERC20 fee transfers)
	/// that need to persist state changes but should NOT increment the caller's nonce.
	///
	/// # Use Cases
	/// - ERC20 fee payment transfers during `OnChargeEVMTransaction`
	/// - Internal token transfers that are part of a larger transaction
	/// - Any call that should not consume a separate nonce
	///
	/// # Arguments
	/// * `source` - The caller address (msg.sender, nonce NOT modified)
	/// * `target` - The contract to call
	/// * `input` - Encoded function call data
	/// * `gas_limit` - Maximum gas for the call
	/// * `config` - EVM configuration
	///
	/// # Returns
	/// * `Ok(CallInfo)` - Call result with return data
	/// * `Err(RunnerError)` - If the call fails
	fn call_as_internal_call(
		source: H160,
		target: H160,
		input: Vec<u8>,
		gas_limit: u64,
		config: &evm::Config,
	) -> Result<CallInfo, RunnerError<Self::Error>>;
}
