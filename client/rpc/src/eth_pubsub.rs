// This file is part of Frontier.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: GPL-3.0-or-later WITH Classpath-exception-2.0

// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.

// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
// GNU General Public License for more details.

// You should have received a copy of the GNU General Public License
// along with this program. If not, see <https://www.gnu.org/licenses/>.

use std::{
	marker::PhantomData,
	sync::{atomic::Ordering, Arc},
	time::Duration,
};

use ethereum::TransactionV3 as EthereumTransaction;
use futures::{
	future::{self, Either},
	stream::BoxStream,
	FutureExt as _, StreamExt as _,
};
use jsonrpsee::{
	core::{server::SendTimeoutError, traits::IdProvider},
	server::PendingSubscriptionSink,
	SubscriptionMessage,
};
use log::debug;
use tokio::sync::broadcast::error::RecvError;
// Substrate
use sc_client_api::{
	backend::{Backend, StorageProvider},
	client::BlockchainEvents,
};
use sc_network_sync::SyncingService;
use sc_rpc::{
	utils::{BoundedVecDeque, PendingSubscription, Subscription},
	SubscriptionTaskExecutor,
};
use sc_service::config::RpcSubscriptionIdProvider;
use sc_transaction_pool_api::{InPoolTransaction, TransactionPool, TxHash};
use sp_api::{ApiExt, ProvideRuntimeApi};
use sp_blockchain::HeaderBackend;
use sp_consensus::SyncOracle;
use sp_runtime::traits::{Block as BlockT, UniqueSaturatedInto};
// Frontier
use fc_mapping_sync::{EthereumBlockNotification, EthereumBlockNotificationSinks};
use fc_rpc_core::{
	types::{
		pubsub::{Kind, Params, PubSubResult, PubSubSyncing, SyncingStatus},
		FilteredParams,
	},
	EthPubSubApiServer,
};
use fc_storage::StorageOverride;
use fp_rpc::EthereumRuntimeRPCApi;

use crate::{eth::filter::log_matches_filter, LogsJournal, LogsJournalEntry};

#[derive(Clone, Debug)]
pub struct EthereumSubIdProvider;
impl IdProvider for EthereumSubIdProvider {
	fn next_id(&self) -> jsonrpsee::types::SubscriptionId<'static> {
		format!("0x{}", hex::encode(rand::random::<u128>().to_le_bytes())).into()
	}
}
impl RpcSubscriptionIdProvider for EthereumSubIdProvider {}

/// Eth pub-sub API implementation.
pub struct EthPubSub<B: BlockT, P: ?Sized, C, BE> {
	pool: Arc<P>,
	client: Arc<C>,
	sync: Arc<SyncingService<B>>,
	executor: SubscriptionTaskExecutor,
	storage_override: Arc<dyn StorageOverride<B>>,
	starting_block: u64,
	pubsub_notification_sinks: Arc<EthereumBlockNotificationSinks<EthereumBlockNotification<B>>>,
	logs_journal: Arc<LogsJournal>,
	_marker: PhantomData<BE>,
}

impl<B: BlockT, P: ?Sized, C, BE> Clone for EthPubSub<B, P, C, BE> {
	fn clone(&self) -> Self {
		Self {
			pool: self.pool.clone(),
			client: self.client.clone(),
			sync: self.sync.clone(),
			executor: self.executor.clone(),
			storage_override: self.storage_override.clone(),
			starting_block: self.starting_block,
			pubsub_notification_sinks: self.pubsub_notification_sinks.clone(),
			logs_journal: self.logs_journal.clone(),
			_marker: PhantomData::<BE>,
		}
	}
}

impl<B: BlockT, P: ?Sized, C, BE> EthPubSub<B, P, C, BE>
where
	P: TransactionPool<Block = B, Hash = B::Hash> + 'static,
	C: ProvideRuntimeApi<B>,
	C::Api: EthereumRuntimeRPCApi<B>,
	C: HeaderBackend<B> + StorageProvider<B, BE>,
	BE: Backend<B> + 'static,
{
	pub fn new(
		pool: Arc<P>,
		client: Arc<C>,
		sync: Arc<SyncingService<B>>,
		executor: SubscriptionTaskExecutor,
		storage_override: Arc<dyn StorageOverride<B>>,
		pubsub_notification_sinks: Arc<
			EthereumBlockNotificationSinks<EthereumBlockNotification<B>>,
		>,
		logs_journal: Arc<LogsJournal>,
	) -> Self {
		// Capture the best block as seen on initialization. Used for syncing subscriptions.
		let best_number = client.info().best_number;
		let starting_block = UniqueSaturatedInto::<u64>::unique_saturated_into(best_number);
		Self {
			pool,
			client,
			sync,
			executor,
			storage_override,
			starting_block,
			pubsub_notification_sinks,
			logs_journal,
			_marker: PhantomData,
		}
	}

	/// Convert a block notification into a stream of `newHeads` items.
	/// For reorgs this emits enacted headers followed by the new best block.
	fn new_heads_from_notification(
		&self,
		notification: EthereumBlockNotification<B>,
	) -> BoxStream<'static, PubSubResult> {
		if !notification.is_new_best {
			return futures::stream::empty().boxed();
		}

		if let Some(reorg_info) = notification.reorg_info {
			debug!(
				target: "eth-pubsub",
				"Reorg detected: new_best={:?}, {} blocks retracted, {} blocks enacted",
				reorg_info.new_best,
				reorg_info.retracted.len(),
				reorg_info.enacted.len()
			);

			let pubsub = self.clone();
			let enacted = reorg_info.enacted.clone();
			let new_best = reorg_info.new_best;
			return futures::stream::iter(
				enacted
					.into_iter()
					.chain(std::iter::once(new_best))
					.filter_map(move |hash| pubsub.storage_override.current_block(hash))
					.map(PubSubResult::header),
			)
			.boxed();
		}

		let maybe_header = self
			.storage_override
			.current_block(notification.hash)
			.map(PubSubResult::header);
		futures::stream::iter(maybe_header).boxed()
	}

	fn pending_transactions(&self, hash: &TxHash<P>) -> future::Ready<Option<PubSubResult>> {
		let res = if let Some(xt) = self.pool.ready_transaction(hash) {
			let best_block = self.client.info().best_hash;

			let api = self.client.runtime_api();

			let api_version = if let Ok(Some(api_version)) =
				api.api_version::<dyn EthereumRuntimeRPCApi<B>>(best_block)
			{
				api_version
			} else {
				return future::ready(None);
			};

			let xts = vec![xt.data().as_ref().clone()];

			let txs: Option<Vec<EthereumTransaction>> = if api_version > 1 {
				api.extrinsic_filter(best_block, xts).ok()
			} else {
				#[allow(deprecated)]
				if let Ok(legacy) = api.extrinsic_filter_before_version_2(best_block, xts) {
					Some(legacy.into_iter().map(|tx| tx.into()).collect())
				} else {
					None
				}
			};

			match txs {
				Some(txs) => {
					if txs.len() == 1 {
						Some(txs[0].clone())
					} else {
						None
					}
				}
				_ => None,
			}
		} else {
			None
		};
		future::ready(res.map(|tx| PubSubResult::transaction_hash(&tx)))
	}

	async fn syncing_status(&self) -> PubSubSyncing {
		if self.sync.is_major_syncing() {
			// Best imported block.
			let current_number = self.client.info().best_number;
			// Get the target block to sync.
			let highest_number = self
				.sync
				.status()
				.await
				.ok()
				.and_then(|status| status.best_seen_block);

			PubSubSyncing::Syncing(SyncingStatus {
				starting_block: self.starting_block,
				current_block: UniqueSaturatedInto::<u64>::unique_saturated_into(current_number),
				highest_block: highest_number
					.map(UniqueSaturatedInto::<u64>::unique_saturated_into),
			})
		} else {
			PubSubSyncing::Synced(false)
		}
	}
}

impl<B: BlockT, P: ?Sized, C, BE> EthPubSubApiServer for EthPubSub<B, P, C, BE>
where
	B: BlockT,
	P: TransactionPool<Block = B, Hash = B::Hash> + 'static,
	C: ProvideRuntimeApi<B>,
	C::Api: EthereumRuntimeRPCApi<B>,
	C: BlockchainEvents<B> + 'static,
	C: HeaderBackend<B> + StorageProvider<B, BE>,
	BE: Backend<B> + 'static,
{
	fn subscribe(&self, pending: PendingSubscriptionSink, kind: Kind, params: Option<Params>) {
		let filtered_params = match params {
			Some(Params::Logs(filter)) => FilteredParams::new(filter),
			_ => FilteredParams::default(),
		};

		let pubsub = self.clone();

		let fut = async move {
			match kind {
				Kind::NewHeads => {
					let (inner_sink, block_notification_stream) =
						sc_utils::mpsc::tracing_unbounded("pubsub_notification_stream", 100_000);
					pubsub.pubsub_notification_sinks.lock().push(inner_sink);
					// Per Ethereum spec, when a reorg occurs, we must emit all headers
					// for the new canonical chain. The reorg_info field in the notification
					// contains the enacted blocks when a reorg occurred.
					let flat_stream = block_notification_stream.flat_map(move |notification| {
						pubsub.new_heads_from_notification(notification)
					});

					PendingSubscription::from(pending)
						.pipe_from_stream(flat_stream, BoundedVecDeque::new(16))
						.await
				}
				Kind::Logs => {
					let stream = journal_logs_stream(pubsub.logs_journal.clone(), filtered_params);
					pipe_logs(pending, stream, LOGS_SEND_TIMEOUT).await
				}
				Kind::NewPendingTransactions => {
					let pool = pubsub.pool.clone();
					let stream = pool
						.import_notification_stream()
						.filter_map(move |hash| pubsub.pending_transactions(&hash));
					PendingSubscription::from(pending)
						.pipe_from_stream(stream, BoundedVecDeque::new(16))
						.await;
				}
				Kind::Syncing => {
					let Ok(sink) = pending.accept().await else {
						return;
					};
					// On connection subscriber expects a value.
					// Because import notifications are only emitted when the node is synced or
					// in case of reorg, the first event is emitted right away.
					let syncing_status = pubsub.syncing_status().await;
					let subscription = Subscription::from(sink);
					if subscription
						.send(&PubSubResult::SyncingStatus(syncing_status))
						.await
						.is_err()
					{
						return;
					}

					// When the node is not under a major syncing (i.e. from genesis), react
					// normally to import notifications.
					//
					// Only send new notifications down the pipe when the syncing status changed.
					let mut stream = pubsub.client.import_notification_stream();
					let mut last_syncing_status = pubsub.sync.is_major_syncing();
					while (stream.next().await).is_some() {
						let syncing_status = pubsub.sync.is_major_syncing();
						if syncing_status != last_syncing_status {
							let syncing_status = pubsub.syncing_status().await;
							if subscription
								.send(&PubSubResult::SyncingStatus(syncing_status))
								.await
								.is_err()
							{
								break;
							}
						}
						last_syncing_status = syncing_status;
					}
				}
			}
		}
		.boxed();

		self.executor
			.spawn("frontier-rpc-subscription", Some("rpc"), fut);
	}
}

/// How long one log may wait for room in the connection's send queue before its subscription is
/// closed, so a client that stops reading cannot hold a journal entry.
const LOGS_SEND_TIMEOUT: Duration = Duration::from_secs(60);

/// Sends every log of `stream`, waiting for room in the connection's send queue.
///
/// `pipe_from_stream` reads ahead into a 16-item buffer and closes the subscription when it fills,
/// so one block with more matching logs than that buffer and the connection's queue (64 by default)
/// closed it even for a fast client. The client is not told when a subscription closes.
async fn pipe_logs(
	pending: PendingSubscriptionSink,
	stream: impl futures::Stream<Item = PubSubResult>,
	send_timeout: Duration,
) {
	let Ok(sink) = pending.accept().await else {
		return;
	};
	let mut stream = std::pin::pin!(stream);
	let mut closed = std::pin::pin!(sink.closed());
	loop {
		let log = match future::select(closed.as_mut(), stream.next()).await {
			Either::Right((Some(log), _)) => log,
			_ => return,
		};
		let msg = SubscriptionMessage::from_json(&log).expect("a log serializes; qed");
		match sink.send_timeout(msg, send_timeout).await {
			Ok(()) => {}
			Err(SendTimeoutError::Timeout(_)) => {
				debug!(
					target: "eth-pubsub",
					"Closing logs subscription; client read nothing for {send_timeout:?}",
				);
				return;
			}
			Err(SendTimeoutError::Closed(_)) => return,
		}
	}
}

/// Streams the journal's logs that match `params`, one at a time.
///
/// Each subscriber keeps only its position in the shared entry; collecting every matching log per
/// subscriber made memory grow with subscribers × logs per block.
fn journal_logs_stream(
	journal: Arc<LogsJournal>,
	params: FilteredParams,
) -> impl futures::Stream<Item = PubSubResult> + Send {
	let rx = journal.subscribe();
	futures::stream::unfold(
		(journal, rx, params, None::<(Arc<LogsJournalEntry>, usize)>),
		|(journal, mut rx, params, mut pending)| async move {
			loop {
				if let Some((entry, from)) = pending.take() {
					if entry.evicted.load(Ordering::Relaxed) {
						debug!(
							target: "eth-pubsub",
							"Closing logs subscription; its entry left the logs journal before it was sent",
						);
						return None;
					}
					if let Some(i) = (from..entry.logs.len())
						.find(|&i| log_matches_filter(&params, &entry.logs[i], false))
					{
						let log = PubSubResult::Log(Box::new(entry.logs[i].clone()));
						return Some((log, (journal, rx, params, Some((entry, i + 1)))));
					}
				}

				let seq = match rx.recv().await {
					Ok(seq) => seq,
					Err(RecvError::Lagged(n)) => {
						debug!(
							target: "eth-pubsub",
							"Closing logs subscription; lagged behind logs journal by {n} entries"
						);
						return None;
					}
					Err(RecvError::Closed) => return None,
				};
				let Some(entry) = journal.entry(seq) else {
					debug!(
						target: "eth-pubsub",
						"Closing logs subscription; its entry left the logs journal before it was read",
					);
					return None;
				};

				if !entry.complete {
					debug!(
						target: "eth-pubsub",
						"Closing logs subscription after incomplete journal entry",
					);
					return None;
				}

				pending = Some((entry, 0));
			}
		},
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	use ethereum_types::{H160, H256};
	use fc_rpc_core::types::{Bytes, Filter, Log, VariadicValue};

	fn log(address: u8) -> Log {
		Log {
			address: H160::repeat_byte(address),
			topics: vec![H256::repeat_byte(address)],
			data: Bytes(vec![address]),
			block_hash: None,
			block_number: None,
			transaction_hash: None,
			transaction_index: None,
			log_index: None,
			transaction_log_index: None,
			removed: false,
		}
	}

	fn logs_of(addresses: &[u8]) -> Vec<Log> {
		addresses.iter().map(|&a| log(a)).collect()
	}

	fn journal(max_entries: usize) -> Arc<LogsJournal> {
		Arc::new(LogsJournal::without_worker(crate::LogsJournalConfig {
			max_entries,
			..Default::default()
		}))
	}

	fn addresses(results: Vec<PubSubResult>) -> Vec<u8> {
		results
			.into_iter()
			.map(|r| match r {
				PubSubResult::Log(log) => log.address.0[0],
				_ => panic!("not a log"),
			})
			.collect()
	}

	#[test]
	fn journal_logs_stream_yields_matching_logs_in_order_and_stops_at_incomplete_entry() {
		let journal = journal(8);
		let params = FilteredParams::new(Filter {
			address: Some(VariadicValue::Single(H160::repeat_byte(1))),
			..Default::default()
		});
		let stream = journal_logs_stream(journal.clone(), params);
		journal.push(true, logs_of(&[1, 2, 1, 1]));
		journal.push(true, logs_of(&[2, 2])); // nothing matches
		journal.push(true, logs_of(&[2, 1]));
		journal.push(false, logs_of(&[1])); // closes the subscription
		journal.push(true, logs_of(&[1]));

		let results = futures::executor::block_on(stream.collect::<Vec<_>>());
		assert_eq!(addresses(results), vec![1, 1, 1, 1]);
	}

	#[test]
	fn journal_logs_stream_closes_when_lagged() {
		let journal = journal(2);
		let stream = journal_logs_stream(journal.clone(), FilteredParams::default());
		for _ in 0..3 {
			journal.push(true, logs_of(&[1]));
		}

		let results = futures::executor::block_on(stream.collect::<Vec<_>>());
		assert!(results.is_empty());
	}

	#[test]
	fn journal_logs_stream_closes_once_its_entry_is_evicted() {
		let journal = journal(1);
		let mut stream = Box::pin(journal_logs_stream(
			journal.clone(),
			FilteredParams::default(),
		));
		journal.push(true, logs_of(&[1, 1]));

		assert!(futures::executor::block_on(stream.next()).is_some());
		journal.push(true, logs_of(&[1])); // evicts the entry being sent
		assert!(futures::executor::block_on(stream.next()).is_none());
	}

	#[test]
	fn journal_logs_stream_closes_when_its_entry_left_before_it_was_read() {
		let journal = journal(1);
		let mut stream = Box::pin(journal_logs_stream(
			journal.clone(),
			FilteredParams::default(),
		));
		journal.push(true, logs_of(&[1]));
		journal.push(true, logs_of(&[2])); // evicts the first entry, still unread

		assert!(futures::executor::block_on(stream.next()).is_none());
	}

	/// Subscribes to `pipe_logs` over `stream` with a connection queue of `queue` messages. The
	/// returned `Notify` fires once `pipe_logs` returns.
	async fn subscribe<S>(
		stream: S,
		queue: usize,
		send_timeout: Duration,
	) -> (
		jsonrpsee::core::server::Subscription,
		Arc<tokio::sync::Notify>,
	)
	where
		S: futures::Stream<Item = PubSubResult> + Send + 'static,
	{
		let done = Arc::new(tokio::sync::Notify::new());
		let stream = Arc::new(std::sync::Mutex::new(Some(stream)));
		let mut module = jsonrpsee::RpcModule::new(());
		let notify = done.clone();
		module
			.register_subscription("sub", "notif", "unsub", move |_, pending, _, _| {
				let stream = stream.lock().unwrap().take().expect("subscribed once");
				let notify = notify.clone();
				async move {
					pipe_logs(pending, stream, send_timeout).await;
					notify.notify_one();
				}
			})
			.unwrap();
		let sub = module
			.subscribe("sub", jsonrpsee::rpc_params![], queue)
			.await
			.unwrap();
		(sub, done)
	}

	fn logs(count: u8) -> impl futures::Stream<Item = PubSubResult> {
		futures::stream::iter((0..count).map(|a| PubSubResult::Log(Box::new(log(a)))))
	}

	#[tokio::test]
	async fn pipe_logs_sends_a_burst_larger_than_the_queue_in_order() {
		let (mut sub, _) = subscribe(logs(200), 4, Duration::from_secs(60)).await;
		for a in 0..200u8 {
			let (log, _) = sub
				.next::<jsonrpsee::core::JsonValue>()
				.await
				.unwrap()
				.unwrap();
			let expected = jsonrpsee::core::to_json_value(H160::repeat_byte(a)).unwrap();
			assert_eq!(log["address"], expected);
		}
	}

	#[tokio::test]
	async fn pipe_logs_closes_when_the_client_stops_reading() {
		let (mut sub, done) = subscribe(logs(200), 4, Duration::from_millis(50)).await;
		tokio::time::timeout(Duration::from_secs(5), done.notified())
			.await
			.expect("pipe_logs returns after the send timeout");
		let mut received = 0;
		while let Some(log) = sub.next::<jsonrpsee::core::JsonValue>().await {
			log.unwrap();
			received += 1;
		}
		assert_eq!(received, 4);
	}

	#[tokio::test]
	async fn pipe_logs_returns_when_the_client_unsubscribes_while_idle() {
		let stream = futures::stream::pending::<PubSubResult>();
		let (sub, done) = subscribe(stream, 4, Duration::from_secs(60)).await;
		drop(sub);
		tokio::time::timeout(Duration::from_secs(5), done.notified())
			.await
			.expect("pipe_logs returns once the subscription closes");
	}
}
