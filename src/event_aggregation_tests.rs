#[cfg(test)]
mod tests {
    use super::event_aggregation::{
        AggregationConfig, AggregationMetric, AggregationStorageKey, EventAggregationLedger,
        EventAggregationLedgerClient, WindowType, TTL_BUMP_THRESHOLD_LEDGERS, TTL_EXTEND_LEDGERS,
    };
    use soroban_sdk::{
        testutils::{Address as _, Ledger as _},
        Address, Env, Symbol,
    };

    #[test]
    fn test_create_and_query_aggregation_view() {
        let env = Env::default();
        env.mock_all_auths();

        let contract_id = env.register(EventAggregationLedger, ());
        let client = EventAggregationLedgerClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let view_id = Symbol::new(&env, "hourly_sum");
        let event_type = Symbol::new(&env, "payment");
        let config = AggregationConfig {
            view_id: view_id.clone(),
            event_type,
            metric: AggregationMetric::All,
            window_type: WindowType::Tumbling {
                window_size_seconds: 3600,
            },
            version: 1,
        };

        client.create_aggregation_view(&admin, &config);

        // Record event values
        client.record_event_for_aggregation(&view_id, &100, &3610);
        client.record_event_for_aggregation(&view_id, &200, &3620);
        client.record_event_for_aggregation(&view_id, &300, &3630);

        let results = client.query_aggregation(&view_id, &3600, &7200);
        assert_eq!(results.len(), 1);

        let window = results.get(0).unwrap();
        assert_eq!(window.count, 3);
        assert_eq!(window.sum, 600);
        assert_eq!(window.min, 100);
        assert_eq!(window.max, 300);
        assert_eq!(window.avg_scaled, 2_000_000); // 200 * 10,000
    }

    #[test]
    fn test_migration_aggregation_view() {
        let env = Env::default();
        env.mock_all_auths();

        let contract_id = env.register(EventAggregationLedger, ());
        let client = EventAggregationLedgerClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let view_id = Symbol::new(&env, "daily_count");
        let event_type = Symbol::new(&env, "log");
        let config = AggregationConfig {
            view_id: view_id.clone(),
            event_type: event_type.clone(),
            metric: AggregationMetric::Count,
            window_type: WindowType::Tumbling {
                window_size_seconds: 86400,
            },
            version: 1,
        };

        client.create_aggregation_view(&admin, &config);
        client.record_event_for_aggregation(&view_id, &1, &100);

        let new_config = AggregationConfig {
            view_id: view_id.clone(),
            event_type,
            metric: AggregationMetric::All,
            window_type: WindowType::Tumbling {
                window_size_seconds: 86400,
            },
            version: 2,
        };

        client.migrate_aggregation_view(&admin, &view_id, &2, &new_config);

        let cfg = client.get_view_config(&view_id);
        assert_eq!(cfg.version, 2);
    }

    #[test]
    fn writes_keep_aggregation_entries_live_across_ledger_advancement() {
        let env = Env::default();
        env.mock_all_auths();

        let contract_id = env.register(EventAggregationLedger, ());
        let client = EventAggregationLedgerClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let view_id = Symbol::new(&env, "hourly_sum");
        let config = AggregationConfig {
            view_id: view_id.clone(),
            event_type: Symbol::new(&env, "payment"),
            metric: AggregationMetric::All,
            window_type: WindowType::Tumbling {
                window_size_seconds: 3600,
            },
            version: 1,
        };
        client.create_aggregation_view(&admin, &config);
        client.record_event_for_aggregation(&view_id, &100, &3610);

        let cfg_key = AggregationStorageKey::ViewConfig(view_id.clone());
        let win_key = AggregationStorageKey::ViewWindow(view_id.clone(), 3600);
        let list_key = AggregationStorageKey::WindowTimestamps(view_id.clone());
        env.as_contract(&contract_id, || {
            let persistent = env.storage().persistent();
            assert_eq!(persistent.get_ttl(&cfg_key), TTL_EXTEND_LEDGERS);
            assert_eq!(persistent.get_ttl(&win_key), TTL_EXTEND_LEDGERS);
            assert_eq!(persistent.get_ttl(&list_key), TTL_EXTEND_LEDGERS);
            assert_eq!(env.storage().instance().get_ttl(), TTL_EXTEND_LEDGERS);
        });

        // Age the ledger until the entries fall below the bump threshold.
        let aged = TTL_EXTEND_LEDGERS - TTL_BUMP_THRESHOLD_LEDGERS + 10;
        env.ledger().with_mut(|l| l.sequence_number += aged);
        env.as_contract(&contract_id, || {
            assert!(
                env.storage().persistent().get_ttl(&win_key) < TTL_BUMP_THRESHOLD_LEDGERS
            );
        });

        // Recording another event refreshes the mutated window and index,
        // and the materialized data remains queryable.
        client.record_event_for_aggregation(&view_id, &200, &3620);
        env.as_contract(&contract_id, || {
            assert_eq!(
                env.storage().persistent().get_ttl(&win_key),
                TTL_EXTEND_LEDGERS
            );
            assert_eq!(
                env.storage().persistent().get_ttl(&list_key),
                TTL_EXTEND_LEDGERS
            );
        });
        let results = client.query_aggregation(&view_id, &3600, &7200);
        assert_eq!(results.len(), 1);
        assert_eq!(results.get(0).unwrap().sum, 300);
    }
}
