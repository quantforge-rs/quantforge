-- Schema 12: the tables the build before the account log (a0f96b1) wrote, as it wrote them:
-- schema-11.sql opened by that build, which migrated it, then given an operator's orders through that
-- build's order journal: a limit buy filled in part, a market sell refused, and a limit sell nothing
-- answered. Dumped by Python's sqlite3, with rows a migration must carry forward unchanged. Loaded by
-- tests/storage/migration_account_events.rs.
BEGIN TRANSACTION;
CREATE TABLE automation_profiles (
                  profile_id TEXT PRIMARY KEY,
                  venue TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  category TEXT NOT NULL,
                  owner_tag TEXT NOT NULL UNIQUE,
                  created_at_ms INTEGER NOT NULL
                );
INSERT INTO "automation_profiles" VALUES('main','bybit','testnet','venue','71002233','linear','k3x9p2',1792627200000);
INSERT INTO "automation_profiles" VALUES('second','binance','testnet','venue','9001234','inverse','m7q2w8',1792627205000);
CREATE TABLE bot_runs (
  run_id TEXT PRIMARY KEY,
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  interval TEXT NOT NULL,
  strategy_name TEXT NOT NULL,
  status TEXT NOT NULL,
  state_json TEXT NOT NULL,
  started_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  stopped_at_ms INTEGER,
  last_error TEXT
, environment TEXT, account_kind TEXT, account_id TEXT, identity_source TEXT NOT NULL DEFAULT 'legacy', identity_at_ms INTEGER, legacy_state_json TEXT);
INSERT INTO "bot_runs" VALUES('run-a','binance_spot','BTCUSDT','1m','sma_cross','stopped','{"execution_mode":"DryRun","last_error":null,"last_processed_open_time_ms":1792454460000,"market":{"exchange":"BinanceSpot","interval":"M1","symbol":"BTCUSDT"},"position":{"entry_order_id":null,"entry_price":null,"entry_time_ms":null,"qty":"0"},"run_id":"run-a","started_at_ms":1792454400000,"status":"Stopped","stopped_at_ms":1792454520000,"strategy_config":{"fast":20,"kind":"sma_cross","slow":50},"strategy_name":"sma_cross","updated_at_ms":1792454520000}',1792454400000,1792454520000,1792454520000,NULL,'testnet',NULL,NULL,'adopted',1794144114880,'{"run_id":"run-a","market":{"exchange":"BinanceSpot","symbol":"BTCUSDT","interval":"M1"},"strategy_name":"sma_cross","strategy_config":{"kind":"sma_cross","fast":20,"slow":50},"execution_mode":"DryRun","status":"Stopped","last_processed_open_time_ms":1792454460000,"started_at_ms":1792454400000,"updated_at_ms":1792454520000,"stopped_at_ms":1792454520000,"last_error":null,"position":{"qty":"0","entry_price":null,"entry_time_ms":null,"entry_order_id":null}}');
INSERT INTO "bot_runs" VALUES('run-b','binance_spot','BTCUSDT','1m','sma_cross','running','{"execution_mode":"Live","last_error":null,"last_processed_open_time_ms":1792454460000,"market":{"exchange":"BinanceSpot","interval":"M1","symbol":"BTCUSDT"},"position":{"entry_order_id":"7","entry_price":"3933.07","entry_time_ms":1792454460100,"qty":"0.0254"},"run_id":"run-b","started_at_ms":1792454400000,"status":"Running","stopped_at_ms":null,"strategy_config":{"fast":20,"kind":"sma_cross","slow":50},"strategy_name":"sma_cross","updated_at_ms":1792454520000}',1792454400000,1792454520000,NULL,NULL,NULL,NULL,NULL,'legacy',NULL,'{"run_id":"run-b","market":{"exchange":"BinanceSpot","symbol":"BTCUSDT","interval":"M1"},"strategy_name":"sma_cross","strategy_config":{"kind":"sma_cross","fast":20,"slow":50},"execution_mode":"Live","status":"Running","last_processed_open_time_ms":1792454460000,"started_at_ms":1792454400000,"updated_at_ms":1792454520000,"stopped_at_ms":null,"last_error":null,"position":{"qty":"0.0254","entry_price":"3933.07","entry_time_ms":1792454460100,"entry_order_id":7}}');
CREATE TABLE bundles (
                  code_hash TEXT PRIMARY KEY,
                  size_bytes INTEGER NOT NULL,
                  data BLOB NOT NULL,
                  stored_at_ms INTEGER NOT NULL
                );
INSERT INTO "bundles" VALUES('sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880',256,X'000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F202122232425262728292A2B2C2D2E2F303132333435363738393A3B3C3D3E3F404142434445464748494A4B4C4D4E4F505152535455565758595A5B5C5D5E5F606162636465666768696A6B6C6D6E6F707172737475767778797A7B7C7D7E7F808182838485868788898A8B8C8D8E8F909192939495969798999A9B9C9D9E9FA0A1A2A3A4A5A6A7A8A9AAABACADAEAFB0B1B2B3B4B5B6B7B8B9BABBBCBDBEBFC0C1C2C3C4C5C6C7C8C9CACBCCCDCECFD0D1D2D3D4D5D6D7D8D9DADBDCDDDEDFE0E1E2E3E4E5E6E7E8E9EAEBECEDEEEFF0F1F2F3F4F5F6F7F8F9FAFBFCFDFEFF',1792454410000);
INSERT INTO "bundles" VALUES('sha256:040711db302c22bf7edb1dccf649ac2c4cb0850ab4a8fa1d4c24f768afad3333',32,X'7175616E74666F7267652E746F6D6C0000000000000000000000000000000078',1792454420000);
CREATE TABLE candles (
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  interval TEXT NOT NULL,
  open_time_ms INTEGER NOT NULL,
  close_time_ms INTEGER NOT NULL,
  open TEXT NOT NULL,
  high TEXT NOT NULL,
  low TEXT NOT NULL,
  close TEXT NOT NULL,
  volume TEXT NOT NULL,
  trades INTEGER,
  PRIMARY KEY (exchange, symbol, interval, open_time_ms)
);
INSERT INTO "candles" VALUES('binance_spot','BTCUSDT','1m',1792454400000,1792454459999,'67012.34000000','67020.00000000','67001.10000000','67015.50000000','12.04510000',1234);
INSERT INTO "candles" VALUES('binance_spot','BTCUSDT','1m',1792540800000,1792540859999,'67100.00','67100.00','67100.00','67100.00','1.000',7);
INSERT INTO "candles" VALUES('binance_spot','BTCUSDT','1m',1792540860000,1792540919999,'67100.00','67105.50','67099.90','67101.10','0.50000000',NULL);
INSERT INTO "candles" VALUES('binance_spot','ETHUSDT','8h',1792454400000,1792483199999,'3500.10','3510.00','3490.00','3505.55','100.0000',55);
CREATE TABLE "closed_trades" (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  run_id TEXT NOT NULL,
                  symbol TEXT NOT NULL,
                  entry_time_ms INTEGER NOT NULL,
                  exit_time_ms INTEGER NOT NULL,
                  entry_price TEXT NOT NULL,
                  exit_price TEXT NOT NULL,
                  qty TEXT NOT NULL,
                  gross_quote_pnl TEXT NOT NULL,
                  entry_order_id TEXT,
                  exit_order_id TEXT
                );
INSERT INTO "closed_trades" VALUES(1,'run-a','BTCUSDT',1792454400000,1792454520000,'67012.34','67015.50','0.010','0.0316','7','8');
INSERT INTO "closed_trades" VALUES(2,'run-a','BTCUSDT',1792454400000,1792454520000,'67012.34','67015.50','0.010','0.0316',NULL,NULL);
CREATE TABLE execution_fills (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  venue TEXT NOT NULL,
                  category TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  profile_id TEXT,
                  symbol TEXT NOT NULL,
                  trade_id TEXT NOT NULL,
                  venue_order_id TEXT NOT NULL,
                  operation_id INTEGER,
                  cycle_id INTEGER,
                  fill_json TEXT NOT NULL,
                  time_ms INTEGER NOT NULL,
                  recorded_at_ms INTEGER NOT NULL,
                  UNIQUE (venue, category, environment, account_kind, account_id, symbol, trade_id)
                );
CREATE TABLE execution_incidents (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  venue TEXT NOT NULL,
                  category TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  profile_id TEXT NOT NULL,
                  incident_key TEXT NOT NULL,
                  kind TEXT NOT NULL,
                  symbol TEXT,
                  state TEXT NOT NULL,
                  revision INTEGER NOT NULL,
                  incident_json TEXT NOT NULL,
                  opened_at_ms INTEGER NOT NULL,
                  cleared_at_ms INTEGER,
                  UNIQUE (venue, category, environment, account_kind, account_id, incident_key)
                );
CREATE TABLE execution_intents (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  venue TEXT NOT NULL,
                  category TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  profile_id TEXT NOT NULL,
                  signal_id TEXT NOT NULL,
                  kind TEXT NOT NULL,
                  symbol TEXT NOT NULL,
                  side TEXT NOT NULL,
                  state TEXT NOT NULL,
                  entry_slot INTEGER,
                  operation_id INTEGER,
                  cycle_id INTEGER,
                  revision INTEGER NOT NULL,
                  intent_json TEXT NOT NULL,
                  created_at_ms INTEGER NOT NULL,
                  updated_at_ms INTEGER NOT NULL,
                  UNIQUE (venue, category, environment, account_kind, account_id, profile_id, signal_id),
                  UNIQUE (venue, category, environment, account_kind, account_id, symbol, entry_slot)
                );
CREATE TABLE execution_operations (
                  operation_id INTEGER PRIMARY KEY AUTOINCREMENT,
                  venue TEXT NOT NULL,
                  category TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  profile_id TEXT,
                  kind TEXT NOT NULL,
                  operation_key TEXT,
                  symbol TEXT NOT NULL,
                  signal_id TEXT,
                  cycle_id INTEGER,
                  replace_state TEXT,
                  revision INTEGER NOT NULL,
                  operation_json TEXT NOT NULL,
                  created_at_ms INTEGER NOT NULL,
                  updated_at_ms INTEGER NOT NULL,
                  UNIQUE (venue, category, environment, account_kind, account_id, operation_key)
                );
INSERT INTO "execution_operations" VALUES(1,'bybit','linear','testnet','venue','71002233','main','entry',NULL,'SOLUSDT',NULL,NULL,NULL,1,'{"format":1,"id":1,"scope":{"venue":"Bybit","category":"Linear","environment":"Testnet","account":{"Venue":"71002233"},"profile":"main"},"kind":"Entry","key":null,"instrument":{"exchange":"BybitLinear","symbol":"SOLUSDT","settle":"USDT"},"signal":null,"cycle":null,"replacement":null}',1792800002000,1792800002000);
CREATE TABLE execution_orders (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  venue TEXT NOT NULL,
                  category TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  profile_id TEXT,
                  operation_id INTEGER NOT NULL,
                  client_order_id TEXT NOT NULL,
                  symbol TEXT NOT NULL,
                  venue_order_id TEXT,
                  phase TEXT NOT NULL,
                  revision INTEGER NOT NULL,
                  order_json TEXT NOT NULL,
                  recorded_at_ms INTEGER NOT NULL,
                  updated_at_ms INTEGER NOT NULL,
                  UNIQUE (venue, category, environment, account_kind, account_id, client_order_id)
                );
CREATE TABLE job_logs (
                  job_id TEXT PRIMARY KEY,
                  log_json TEXT NOT NULL,
                  stored_at_ms INTEGER NOT NULL
                );
INSERT INTO "job_logs" VALUES('dddddddddddddddddddddddddddddddd','{"dropped_lines":2,"lines":[{"seq":3,"at_ms":1794448887334,"level":"info","message":"crossed up at bar 3; target long"},{"seq":4,"at_ms":1794448887334,"level":"warning","message":"closed out at the end: the position was still open"}],"progress":{"bars_done":15,"bars_total":15}}',1792454502000);
INSERT INTO "job_logs" VALUES('eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee','{"dropped_lines":0,"lines":[{"seq":1,"at_ms":1794448887338,"level":"info","message":"started on 币安人生USDT"},{"seq":2,"at_ms":1794448887338,"level":"warning","message":"tab\tand \"quotes\" and a \\ backslash"}],"progress":{"bars_done":7,"bars_total":15}}',1792454522000);
INSERT INTO "job_logs" VALUES('11111111111111111111111111111111','{"dropped_lines":0,"lines":[{"seq":1,"at_ms":1794448887339,"level":"error","message":"the strategy raised: division by zero"}]}',1792454531000);
CREATE TABLE job_provenance (
                  job_id TEXT PRIMARY KEY,
                  identity TEXT NOT NULL,
                  provenance_json TEXT NOT NULL,
                  backend TEXT NOT NULL,
                  schema_version INTEGER NOT NULL,
                  recorded_at_ms INTEGER NOT NULL
                );
INSERT INTO "job_provenance" VALUES('00000000000000000000000000000001','sha256:daa2aea9ace07df8102c25776863a2106b49a97f5dec9ca64e318158227a6599','{"format":1,"inputs":{"symbol":"BTCUSDT"}}','sqlite',11,1792900000000);
CREATE TABLE job_results (
                  hash TEXT PRIMARY KEY,
                  size_bytes INTEGER NOT NULL,
                  data BLOB NOT NULL,
                  stored_at_ms INTEGER NOT NULL
                );
INSERT INTO "job_results" VALUES('sha256:ccebe4813b29b68b0365f83d5007cb249e8ef2b9ff7b908e121c605cfb14433b',125,X'28B52FFD207D2D0300F28514197049DCB0F64A09226C93426A445EFDDF287B58881A4AFFBF100B8079735B271352D6E4CAB1D0A10C254209046FDEA790CC5A27964A7BF561000922267A9B21A5525EC18D5FB92B371F1CF4A4D2EDE5BD2206003EC500E420C29FC1800A5EBDE613',1792454472000);
INSERT INTO "job_results" VALUES('sha256:97f8f018614e0d954b58d186f85d5602af10cf61f3866a30c7bdc620f279fd18',1890,X'28B52FFD606206BD100006564B3B50699C356D88CC7444BDD906219719879F108D4AD206B4D06250E7F420A8DCAB84050C71EEFA4BBDB89A2FF25E8493622B5B63D8CA9DDDDDED4D52350033004100F2AC7A403184A8549068FCC4CA1721861035E4114DFC939FFED3B6BB19999FFA8AEA97D5A49D6D7D0D597B7B6AEEEE3E75D8741D268F6A63B7445A392824E17D35144D78E3188A113FC36E29C3FA774B160AFC0BFE8B1FE327FDC4F9B13FF2E3E7C023D6FF92FC59976D6E53860C809A3493B525548D6580E57401143200476365BD6192B707763680C21841EF033FF532551040598CC41A72ECAE46C17F0D3EA284573F14DFEE5266D461D37598A71EA80B81DFC0D5762D59721C6799B43227BD28A59639A9C559386E4EFA8F0910B08E46AAA040F9864C2701828603904804797159480AC703F98071648084A85149A886444A0A4A950EE08291195A371200F434E494220529A3A095FD9F390C3E9AE94F7B5299C897CBE48E91D344DEEC639EB44D7D36F53E668306FFC8FB5B1DDD813C0CCDEFDA22F4959735DBF915505017D9C9D5F570922DBD7D224F9476E660C398BC8BC099F893406CF813CF7F1313B7351ABA0570D9343E489E5533F373FE21AB38406A354D0F51B6EC76DF21620979D35E4BF496896FE9EB742524EF7141D0DE46C88074BFF28A1FCB869BCF1863AD77BFF2E82B3A3428857F25BD98BF8FB30FE18B9CEED9BB03C2A54F6C22AA0E4F5A5C3A49ED054EED5B23E73DF1894FF7A8',1792454472000);
INSERT INTO "job_results" VALUES('sha256:68023f6c7bc035b19a12cfd343debcdd37b9d4f615b7f00664efff2c669b2b39',1186,X'28B52FFD60A203950D00E6D23F3750AD5A03A4AAEA3A5FC9696CBB9D564565542D35618E27D9F1617EDA586DCED22233E604FA9245775E7DA3F5A0E61824F7D87B4FDFCA142E00320036002D96B8DA8818AB1469448D5AAA1FF3DB5F7AF75E9288BFF2AEF9D329BBB9B3B505EEF65E36DC7BEF5BD0270C3D019869991A4C4758A790782A8D2194A8917A50FEDB9C82B75DF666F6DF7B6104CF31965A2AF1D72E3F47E7C6D16995226D4653AFF9137E84FF809A80079CC4EE525C7705990134AFB907D156A1657C641DE0F48859405C15918C84BD50445F84806F9C0DBC0973270316F40943CF4BD1254B2CFC0ECF3DEDCBB472ACE57CDFF7D5DAA9D6D6CAD0A9B6566BF153FC133FC4FFFDF55AA881ADC2AA2425C9B419C0829999AA0E1220E62149515024294A9D8DFD3B1157336F171D03AC7075FA2A03637DBE7E30F1190565ADF3D8C7F03FF4146BF005084C633A7B8E27C84F467076BFF072BD58C71CCD9006CE02B4C152428390B59EC5455906CB80420CC91D8305AD6D80B385FB97AEFE0BD4EFE7A226CC86D2100175714A555DD026F1812F554D77D1EB578C93BEDAA80CDEF56AE32E8735C8F7BD66A436B54E60677C4A1630D3A98D5103',1792454472000);
INSERT INTO "job_results" VALUES('sha256:0d1f555e57855752505b716990d41602cbe835281cddf8d4030c8b930da32d00',125,X'28B52FFD207D350300224615197049DCB0F64A09228C134330249FFEBF2052BC0B2D2CFDFF420B73DEEC35A42AAD23588E968E7549114BC03448FEBC5141997BAD9CAEEDD6680492646649343F83D2B58C05071C0DA2F9F9E0B048D77233E32B0205005B8D01C8036E0065B26A4D32',1792454503000);
INSERT INTO "job_results" VALUES('sha256:7085f9c3cb5997fb3c35ba83100cd61e3e935e9dfd5638708d2017caf784475c',1890,X'28B52FFD606206FD100056164D3C50699C356D88CC7444BDD906219719879F108D4AD206B4D06250E7F420A8DCAB84050C22805629F5E2EA704BDE8B70526C651B526DE5CEEEEEF6262936003500440067F2AC7A403194A8549068FCC4CA3721861235E41155FC939FFED3B6BB1B9B9FFA8BEA97D5A49D6D7D1D597B7B6AEEEE3E85E8749D26BB94F9A83A764BA495834214DE57435185378EA138F103D82D6D58FF6E0903E66FF067FC1A3FE9A7861FFB03FCF841F088F5BF241F116404D62033DBDCA61C79003571266B53A81C4B02CB29032874008EC6CA7AC3246F10ECCC00A53182DE077E6A66BA5080C2188935F4D85D0E83FF1E7C440AAF7E2CBE0D14A2D3759AA722A8CC811FC1D5762D592E86E3A8655E2A735EE6BC5C9452CB9CD4E22C1C37277D480509988346BAB040F9878DC302050F09220226C88C0B435A3C028083A85149A886444A0A4A950EE08291195A3712C0F338E614220529A3A095FD9F390C3E9AB14F1B4499482997491C23A189641D216AE7EEC7B5368ABEFB062DFBC76DB78EDD86140CCDEFDA22F41597F4DAF915105096D9CDADF570CA2DBD7D2E6F1417A0604564BA93C174FEC8413EEEC6E7DFCEBC6E8D066E81BA6C101F48C9AA99B939FF90551C20B59AA6872C5B76BBEF90B144BE69A8254ACBD4B7F475B2128AF79841706F256410BA5E19C78F7DC3CB6780F156B97B79F4D50E2D14C0BF925E0CD9C7DB87C8474EF7ECDD21E1522736E1548727252E95A49622A7F2ADA1F15EF1A90FF3A8',1792454503000);
INSERT INTO "job_results" VALUES('sha256:390a787a9dc6064ff0781e70384eba50c0647b626ab4345664fe64b1c04df44a',1194,X'28B52FFD60AA03950D00C6D23F3750AD5A03A4AAEA3A5FC9696CBB9D564565542D35618E27D9F161EEEB3E7539DB160CE6043EC165DD3DF18DD6839A6390DCDB644FDFCA142D00320036002C71B511315629D2881AB5547FE6F77ED9DD7B4920FECABBE64FA7E4DECED61698BB7BD9B9F7DEF7409F30F40496A9C17484750A89A7D21842891AA907E57F7953E82E98BB99FDF75E18C1738CA5964AFC35CCBFD1B771745AA5489BD1D40A7FC28FF01F5013F08093D85C8A6BAE4033C0C2EBED4174A1D0323EB20E707AC42C20AE8A8846C25E28A22F42C037CE06DE9499939A191EE813869E97A2925F62DE6963A6B572ACE57CDFD7F93C6B6BAD9EADB5A1DA5AADC55FF14FFC11BFC36F7F865BA88129B3AC821424993603C082A199AA0712A0B6998891089114A5CE1EFB1D135F17662F1870A1EB1142F80BC3A81EEFFB4E96F84D5AEA709E636268751AA990CDE218FB9E9B13F2532B94DE4B548B4001F8AA6FED7F2DB3540DBE681EB28E596B998B3CCD3C77A4C3030EAEAA819DADEC7FAE7A5820FE5629A2413F848628488D01AA1A646E9A69509178676BD4FE1B862966ADB4067FBD5ADFE57007F9AED726A94D8D13E0E7EC6E216698F20535',1792454503000);
CREATE TABLE jobs (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  job_id TEXT NOT NULL UNIQUE,
                  state TEXT NOT NULL,
                  bundle_hash TEXT NOT NULL,
                  request_json TEXT NOT NULL,
                  submitted_at_ms INTEGER NOT NULL,
                  started_at_ms INTEGER,
                  finished_at_ms INTEGER,
                  results_json TEXT,
                  failure_json TEXT
                );
INSERT INTO "jobs" VALUES(1,'00000000000000000000000000000001','succeeded','sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880','{"bundle":"sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880","data":{"exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","start_open_ms":1792454400000,"end_open_ms":1792454520000},"backtest":{"initial_cash":"10000","fee_bps":"10","close_out_at_end":true}}',1792454430000,1792454431000,1792454432000,'[{"name":"report","media_type":"application/json","hash":"sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a","size_bytes":2}]',NULL);
INSERT INTO "jobs" VALUES(2,'ffffffffffffffffffffffffffffffff','failed','sha256:040711db302c22bf7edb1dccf649ac2c4cb0850ab4a8fa1d4c24f768afad3333','{"bundle":"sha256:040711db302c22bf7edb1dccf649ac2c4cb0850ab4a8fa1d4c24f768afad3333","data":{"exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","start_open_ms":1792454400000,"end_open_ms":1792454520000},"backtest":{"initial_cash":"10000","fee_bps":"10","close_out_at_end":true}}',1792454440000,1792454441000,1792454441500,NULL,'{"code":"unavailable","message":"this server cannot run Python bundles yet; a later QuantForge release brings the worker runtime"}');
INSERT INTO "jobs" VALUES(3,'0123456789abcdef0123456789abcdef','cancelled','sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880','{"bundle":"sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880","data":{"exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","start_open_ms":1792454400000,"end_open_ms":1792454520000},"backtest":{"initial_cash":"10000","fee_bps":"10","close_out_at_end":true}}',1792454450000,NULL,1792454452000,NULL,NULL);
INSERT INTO "jobs" VALUES(4,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','failed','sha256:040711db302c22bf7edb1dccf649ac2c4cb0850ab4a8fa1d4c24f768afad3333','{"bundle":"sha256:040711db302c22bf7edb1dccf649ac2c4cb0850ab4a8fa1d4c24f768afad3333","data":{"exchange":"binance","category":"spot","symbol":"币安人生USDT","interval":"1m","start_open_ms":1792454400000,"end_open_ms":1792454520000},"backtest":{"initial_cash":"10000","fee_bps":"10","close_out_at_end":true}}',1792454460000,1792454461000,1792454470000,NULL,'{"code":"internal","message":"the server stopped while the job ran; submit it again"}');
INSERT INTO "jobs" VALUES(5,'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','succeeded','sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880','{"bundle":"sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880","data":{"exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","start_open_ms":1792454400000,"end_open_ms":1792454520000},"backtest":{"initial_cash":"10000","fee_bps":"10","close_out_at_end":true}}',1792454470000,1792454471000,1792454472000,'[{"name":"metrics","media_type":"application/json","hash":"sha256:ccebe4813b29b68b0365f83d5007cb249e8ef2b9ff7b908e121c605cfb14433b","size_bytes":125},{"name":"trades","media_type":"application/vnd.apache.arrow.file","hash":"sha256:97f8f018614e0d954b58d186f85d5602af10cf61f3866a30c7bdc620f279fd18","size_bytes":1890},{"name":"equity","media_type":"application/vnd.apache.arrow.file","hash":"sha256:68023f6c7bc035b19a12cfd343debcdd37b9d4f615b7f00664efff2c669b2b39","size_bytes":1186}]',NULL);
INSERT INTO "jobs" VALUES(6,'cccccccccccccccccccccccccccccccc','failed','sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880','{"bundle":"sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880","data":{"exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","start_open_ms":1792454400000,"end_open_ms":1792454520000},"backtest":{"initial_cash":"10000","fee_bps":"10","close_out_at_end":true}}',1792454480000,1792454481000,1792454500000,NULL,'{"code":"internal","message":"the server stopped while the job ran; submit it again"}');
INSERT INTO "jobs" VALUES(7,'dddddddddddddddddddddddddddddddd','succeeded','sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880','{"bundle":"sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880","data":{"exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","start_open_ms":1792454400000,"end_open_ms":1792454520000},"backtest":{"initial_cash":"10000","fee_bps":"10","close_out_at_end":true}}',1792454490000,1792454501000,1792454503000,'[{"name":"metrics","media_type":"application/json","hash":"sha256:0d1f555e57855752505b716990d41602cbe835281cddf8d4030c8b930da32d00","size_bytes":125},{"name":"trades","media_type":"application/vnd.apache.arrow.file","hash":"sha256:7085f9c3cb5997fb3c35ba83100cd61e3e935e9dfd5638708d2017caf784475c","size_bytes":1890},{"name":"equity","media_type":"application/vnd.apache.arrow.file","hash":"sha256:390a787a9dc6064ff0781e70384eba50c0647b626ab4345664fe64b1c04df44a","size_bytes":1194}]',NULL);
INSERT INTO "jobs" VALUES(8,'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee','cancelled','sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880','{"bundle":"sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880","data":{"exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","start_open_ms":1792454400000,"end_open_ms":1792454520000},"backtest":{"initial_cash":"10000","fee_bps":"10","close_out_at_end":true}}',1792454510000,1792454520000,1792454521000,NULL,NULL);
INSERT INTO "jobs" VALUES(9,'11111111111111111111111111111111','failed','sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880','{"bundle":"sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880","data":{"exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","start_open_ms":1792454400000,"end_open_ms":1792454520000},"backtest":{"initial_cash":"10000","fee_bps":"10","close_out_at_end":true}}',1792454511000,1792454530000,1792454532000,NULL,'{"code":"invalid_request","message":"the job''s strategy failed: division by zero"}');
INSERT INTO "jobs" VALUES(10,'22222222222222222222222222222222','running','sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880','{"bundle":"sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880","data":{"exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","start_open_ms":1792454400000,"end_open_ms":1792454520000},"backtest":{"initial_cash":"10000","fee_bps":"10","close_out_at_end":true}}',1792454512000,1792454540000,NULL,NULL,NULL);
INSERT INTO "jobs" VALUES(11,'33333333333333333333333333333333','queued','sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880','{"bundle":"sha256:40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880","data":{"exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","start_open_ms":1792454400000,"end_open_ms":1792454520000},"backtest":{"initial_cash":"10000","fee_bps":"10","close_out_at_end":true}}',1792454513000,NULL,NULL,NULL,NULL);
CREATE TABLE margin_reservations (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  venue TEXT NOT NULL,
                  category TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  profile_id TEXT NOT NULL,
                  operation_id INTEGER NOT NULL UNIQUE,
                  symbol TEXT NOT NULL,
                  pool TEXT NOT NULL,
                  state TEXT NOT NULL,
                  revision INTEGER NOT NULL,
                  reservation_json TEXT NOT NULL,
                  reserved_at_ms INTEGER NOT NULL,
                  released_at_ms INTEGER
                );
CREATE TABLE meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
INSERT INTO "meta" VALUES('schema_version','12');
CREATE TABLE "order_events" (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  run_id TEXT NOT NULL,
                  symbol TEXT NOT NULL,
                  side TEXT NOT NULL,
                  order_type TEXT NOT NULL,
                  status TEXT NOT NULL,
                  order_id TEXT,
                  client_order_id TEXT,
                  transact_time_ms INTEGER,
                  raw_json TEXT NOT NULL,
                  legacy_raw_json TEXT
                );
INSERT INTO "order_events" VALUES(1,'run-b','BTCUSDT','BUY','MARKET','FILLED','7','qf-entry-1',1792454460100,'{"avg_price":null,"client_order_id":"qf-entry-1","cumulative_quote_qty":"99.90","executed_qty":"0.0254","fills":[{"commission":"0.0000254","commission_asset":"BTC","price":"3933.07","qty":"0.0254","trade_id":"42"}],"order_id":"7","order_type":"MARKET","raw":{"orderId":7,"status":"FILLED","workingTime":1792454460100},"requested_qty":null,"requested_quote_qty":"100","side":"Buy","status":"Filled","symbol":"BTCUSDT","transact_time_ms":1792454460100}','{"symbol":"BTCUSDT","side":"Buy","order_type":"MARKET","status":"Filled","order_id":7,"client_order_id":"qf-entry-1","requested_qty":null,"requested_quote_qty":"100","executed_qty":"0.0254","cumulative_quote_qty":"99.90","avg_price":null,"transact_time_ms":1792454460100,"fills":[{"price":"3933.07","qty":"0.0254","commission":"0.0000254","commission_asset":"BTC","trade_id":42}],"raw":{"orderId":7,"status":"FILLED","workingTime":1792454460100}}');
INSERT INTO "order_events" VALUES(2,'run-a','BTCUSDT','SELL','MARKET','FILLED',NULL,'qf-dry-1',1792454520000,'{"symbol":"BTCUSDT","side":"Sell","order_type":"MARKET","status":"Filled","order_id":null,"client_order_id":"qf-dry-1","requested_qty":"0.010","requested_quote_qty":null,"executed_qty":"0.010","cumulative_quote_qty":"670.155","avg_price":"67015.50","transact_time_ms":1792454520000,"fills":[],"raw":{"execution_mode":"dry_run"}}','{"symbol":"BTCUSDT","side":"Sell","order_type":"MARKET","status":"Filled","order_id":null,"client_order_id":"qf-dry-1","requested_qty":"0.010","requested_quote_qty":null,"executed_qty":"0.010","cumulative_quote_qty":"670.155","avg_price":"67015.50","transact_time_ms":1792454520000,"fills":[],"raw":{"execution_mode":"dry_run"}}');
CREATE TABLE order_transitions (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  transition_key TEXT NOT NULL UNIQUE,
                  exchange TEXT NOT NULL,
                  environment TEXT,
                  account_kind TEXT,
                  account_id TEXT,
                  run_id TEXT,
                  symbol TEXT NOT NULL,
                  side TEXT NOT NULL,
                  order_type TEXT NOT NULL,
                  client_order_id TEXT NOT NULL,
                  venue_order_id TEXT,
                  from_status TEXT,
                  status TEXT NOT NULL,
                  executed_qty TEXT NOT NULL,
                  cumulative_quote_qty TEXT,
                  average_price TEXT,
                  rejection_kind TEXT,
                  rejection_code INTEGER,
                  rejection_reason TEXT,
                  source TEXT NOT NULL,
                  venue_time_ms INTEGER,
                  recorded_at_ms INTEGER NOT NULL
                );
INSERT INTO "order_transitions" VALUES(1,'binance_spot|testnet|key:abcdefabcdefabcd|BTCUSDT|client:qf-place-1|PENDING_NEW|1792800000000','binance_spot','testnet','key_fingerprint','abcdefabcdefabcd',NULL,'BTCUSDT','BUY','LIMIT','qf-place-1',NULL,NULL,'PENDING_NEW','0',NULL,NULL,NULL,NULL,NULL,'request',NULL,1792800000000);
INSERT INTO "order_transitions" VALUES(2,'binance_spot|testnet|key:abcdefabcdefabcd|BTCUSDT|order:4242|NEW|0','binance_spot','testnet','key_fingerprint','abcdefabcdefabcd',NULL,'BTCUSDT','BUY','LIMIT','qf-place-1','4242','PENDING_NEW','NEW','0.00000000','0.00000000',NULL,NULL,NULL,NULL,'answer',1792800000010,1792800000015);
INSERT INTO "order_transitions" VALUES(3,'binance_spot|testnet|key:abcdefabcdefabcd|BTCUSDT|order:4242|PARTIALLY_FILLED|0.004','binance_spot','testnet','key_fingerprint','abcdefabcdefabcd',NULL,'BTCUSDT','BUY','LIMIT','qf-place-1','4242','NEW','PARTIALLY_FILLED','0.00400000','120.00172000','30000.43',NULL,NULL,NULL,'query',1792800060000,1792800060005);
INSERT INTO "order_transitions" VALUES(4,'binance_spot|testnet|key:abcdefabcdefabcd|BTCUSDT|client:qf-close-2|PENDING_NEW|1792800120000','binance_spot','testnet','key_fingerprint','abcdefabcdefabcd',NULL,'BTCUSDT','SELL','MARKET','qf-close-2',NULL,NULL,'PENDING_NEW','0',NULL,NULL,NULL,NULL,NULL,'request',NULL,1792800120000);
INSERT INTO "order_transitions" VALUES(5,'binance_spot|testnet|key:abcdefabcdefabcd|BTCUSDT|client:qf-close-2|REJECTED|1792800120010','binance_spot','testnet','key_fingerprint','abcdefabcdefabcd',NULL,'BTCUSDT','SELL','MARKET','qf-close-2',NULL,'PENDING_NEW','REJECTED','0',NULL,NULL,'insufficient_balance',-2010,'Account has insufficient balance for requested action.','answer',NULL,1792800120010);
INSERT INTO "order_transitions" VALUES(6,'binance_spot|testnet|key:abcdefabcdefabcd|BTCUSDT|client:qf-place-3|PENDING_NEW|1792800180000','binance_spot','testnet','key_fingerprint','abcdefabcdefabcd',NULL,'BTCUSDT','SELL','LIMIT','qf-place-3',NULL,NULL,'PENDING_NEW','0',NULL,NULL,NULL,NULL,NULL,'request',NULL,1792800180000);
CREATE TABLE outbox_events (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  venue TEXT NOT NULL,
                  category TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  profile_id TEXT,
                  event_key TEXT NOT NULL,
                  kind TEXT NOT NULL,
                  delivery TEXT NOT NULL,
                  revision INTEGER NOT NULL,
                  event_json TEXT NOT NULL,
                  created_at_ms INTEGER NOT NULL,
                  delivery_at_ms INTEGER,
                  UNIQUE (venue, category, environment, account_kind, account_id, event_key)
                );
CREATE TABLE policy_revisions (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  profile_id TEXT NOT NULL,
                  revision INTEGER NOT NULL,
                  changed_at_ms INTEGER NOT NULL,
                  policy_json TEXT NOT NULL,
                  UNIQUE (profile_id, revision)
                );
INSERT INTO "policy_revisions" VALUES(1,'main',1,1792627200000,'{"format":1,"identity":{"id":"main","account_ref":{"venue":"Bybit","environment":"Testnet","venue_account_id":{"Venue":"71002233"}},"category":"Linear","owner_tag":"k3x9p2"},"revision":1,"label":null,"defaults":{"enabled":false,"risk_percent":null,"stop_percent":null,"leverage":null,"revision":1},"assets":[],"capital":[]}');
INSERT INTO "policy_revisions" VALUES(2,'main',2,1792627201000,'{"format":1,"identity":{"id":"main","account_ref":{"venue":"Bybit","environment":"Testnet","venue_account_id":{"Venue":"71002233"}},"category":"Linear","owner_tag":"k3x9p2"},"revision":2,"label":"trend, linear","defaults":{"enabled":false,"risk_percent":null,"stop_percent":null,"leverage":null,"revision":1},"assets":[],"capital":[]}');
INSERT INTO "policy_revisions" VALUES(3,'main',3,1792627202000,'{"format":1,"identity":{"id":"main","account_ref":{"venue":"Bybit","environment":"Testnet","venue_account_id":{"Venue":"71002233"}},"category":"Linear","owner_tag":"k3x9p2"},"revision":3,"label":"trend, linear","defaults":{"enabled":true,"risk_percent":"1","stop_percent":"3.0","leverage":"5","revision":3},"assets":[],"capital":[]}');
INSERT INTO "policy_revisions" VALUES(4,'main',4,1792627203000,'{"format":1,"identity":{"id":"main","account_ref":{"venue":"Bybit","environment":"Testnet","venue_account_id":{"Venue":"71002233"}},"category":"Linear","owner_tag":"k3x9p2"},"revision":4,"label":"trend, linear","defaults":{"enabled":true,"risk_percent":"1","stop_percent":"3.0","leverage":"5","revision":3},"assets":[{"instrument":{"exchange":"BybitLinear","symbol":"SOLUSDT","settle":"USDT"},"enabled":true,"risk_percent":"0.75","stop":"Inherit","leverage":null,"revision":4}],"capital":[]}');
INSERT INTO "policy_revisions" VALUES(5,'main',5,1792627204000,'{"format":1,"identity":{"id":"main","account_ref":{"venue":"Bybit","environment":"Testnet","venue_account_id":{"Venue":"71002233"}},"category":"Linear","owner_tag":"k3x9p2"},"revision":5,"label":"trend, linear","defaults":{"enabled":true,"risk_percent":"1","stop_percent":"3.0","leverage":"5","revision":3},"assets":[{"instrument":{"exchange":"BybitLinear","symbol":"SOLUSDT","settle":"USDT"},"enabled":true,"risk_percent":"0.75","stop":"Inherit","leverage":null,"revision":4}],"capital":[{"amount":{"amount":"15000.00","asset":"USDT"},"revision":5}]}');
INSERT INTO "policy_revisions" VALUES(6,'second',1,1792627205000,'{"format":1,"identity":{"id":"second","account_ref":{"venue":"Binance","environment":"Testnet","venue_account_id":{"Venue":"9001234"}},"category":"Inverse","owner_tag":"m7q2w8"},"revision":1,"label":null,"defaults":{"enabled":false,"risk_percent":null,"stop_percent":null,"leverage":null,"revision":1},"assets":[],"capital":[]}');
INSERT INTO "policy_revisions" VALUES(7,'second',2,1792627206000,'{"format":1,"identity":{"id":"second","account_ref":{"venue":"Binance","environment":"Testnet","venue_account_id":{"Venue":"9001234"}},"category":"Inverse","owner_tag":"m7q2w8"},"revision":2,"label":null,"defaults":{"enabled":false,"risk_percent":null,"stop_percent":null,"leverage":null,"revision":1},"assets":[],"capital":[{"amount":{"amount":"0.50000000","asset":"BTC"},"revision":2}]}');
CREATE TABLE position_cycles (
                  cycle_id INTEGER PRIMARY KEY,
                  venue TEXT NOT NULL,
                  category TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  profile_id TEXT NOT NULL,
                  symbol TEXT NOT NULL,
                  side TEXT NOT NULL,
                  protection TEXT NOT NULL,
                  open_slot INTEGER,
                  revision INTEGER NOT NULL,
                  cycle_json TEXT NOT NULL,
                  opened_at_ms INTEGER NOT NULL,
                  closed_at_ms INTEGER,
                  updated_at_ms INTEGER NOT NULL,
                  UNIQUE (venue, category, environment, account_kind, account_id, symbol, open_slot)
                );
CREATE TABLE position_leases (
                  venue TEXT NOT NULL,
                  category TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  symbol TEXT NOT NULL,
                  fence INTEGER NOT NULL,
                  holder TEXT,
                  profile_id TEXT,
                  activation_epoch INTEGER,
                  acquired_at_ms INTEGER,
                  expires_at_ms INTEGER,
                  PRIMARY KEY (venue, category, environment, account_kind, account_id, symbol)
                );
INSERT INTO "position_leases" VALUES('bybit','linear','testnet','venue','71002233','SOLUSDT',1,'executor-a','main',1,1792800001000,1792800031000);
CREATE TABLE reservation_pools (
                  venue TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  pool TEXT NOT NULL,
                  revision INTEGER NOT NULL,
                  PRIMARY KEY (venue, environment, account_kind, account_id, pool)
                );
CREATE TABLE schema_migrations (
                  version INTEGER PRIMARY KEY,
                  from_version INTEGER NOT NULL,
                  applied_at_ms INTEGER NOT NULL,
                  quantforge_version TEXT NOT NULL
                );
INSERT INTO "schema_migrations" VALUES(5,4,1794144114814,'0.2.0');
INSERT INTO "schema_migrations" VALUES(6,5,1794425649360,'0.2.0');
INSERT INTO "schema_migrations" VALUES(7,6,1794437823933,'0.2.0');
INSERT INTO "schema_migrations" VALUES(8,7,1794448887333,'0.2.0');
INSERT INTO "schema_migrations" VALUES(9,8,1794700848657,'0.2.0');
INSERT INTO "schema_migrations" VALUES(10,9,1795560575064,'0.2.0');
INSERT INTO "schema_migrations" VALUES(11,10,1797777530517,'0.2.0');
INSERT INTO "schema_migrations" VALUES(12,11,1797829380415,'0.2.0');
CREATE TABLE segment_dirty (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  interval TEXT NOT NULL,
  window_start_ms INTEGER NOT NULL,
  UNIQUE (exchange, symbol, interval, window_start_ms)
);
INSERT INTO "segment_dirty" VALUES(1,'binance_spot','BTCUSDT','1m',1792540800000);
INSERT INTO "segment_dirty" VALUES(2,'binance_spot','ETHUSDT','8h',1792454400000);
CREATE TABLE segment_index (
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  interval TEXT NOT NULL,
  window_start_ms INTEGER NOT NULL,
  first_open_ms INTEGER NOT NULL,
  last_open_ms INTEGER NOT NULL,
  bar_count INTEGER NOT NULL,
  hash TEXT NOT NULL,
  PRIMARY KEY (exchange, symbol, interval, window_start_ms)
);
INSERT INTO "segment_index" VALUES('binance_spot','BTCUSDT','1m',1792454400000,1792454400000,1792454400000,1,'sha256:9b80ffd85cbcbb3c03e5e7ba06b6ad4a7778e10b4845d7f263f518383106778a');
CREATE TABLE segments (
  hash TEXT PRIMARY KEY,
  format INTEGER NOT NULL,
  payload_len INTEGER NOT NULL,
  data BLOB NOT NULL
);
INSERT INTO "segments" VALUES('sha256:9b80ffd85cbcbb3c03e5e7ba06b6ad4a7778e10b4845d7f263f518383106778a',1,113,X'28B52FFD20719D0200C40351465345474D4E540100000000989B56A10100005F829CD20400010E36373031322E33343032302E30312E3131352E350B31322E30343531303030300900201360081070899119009CC7B5B122FEC02501');
CREATE TABLE signal_deliveries (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  venue TEXT NOT NULL,
                  category TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  profile_id TEXT NOT NULL,
                  signal_id TEXT NOT NULL,
                  disposition TEXT NOT NULL,
                  payload_hash TEXT NOT NULL,
                  payload TEXT,
                  fire_time_ms INTEGER NOT NULL,
                  received_at_ms INTEGER NOT NULL
                );
CREATE TABLE signal_inbox (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  venue TEXT NOT NULL,
                  category TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  account_kind TEXT NOT NULL,
                  account_id TEXT NOT NULL,
                  profile_id TEXT NOT NULL,
                  signal_id TEXT NOT NULL,
                  payload_hash TEXT NOT NULL,
                  state TEXT NOT NULL,
                  refusal TEXT,
                  revision INTEGER NOT NULL,
                  signal_json TEXT NOT NULL,
                  received_at_ms INTEGER NOT NULL,
                  judged_at_ms INTEGER,
                  UNIQUE (venue, category, environment, account_kind, account_id, profile_id, signal_id)
                );
CREATE TABLE store_control (
                  id INTEGER PRIMARY KEY CHECK (id = 1),
                  store_id TEXT NOT NULL,
                  environment TEXT,
                  activation TEXT NOT NULL,
                  activation_epoch INTEGER NOT NULL,
                  changed_at_ms INTEGER NOT NULL
                );
INSERT INTO "store_control" VALUES(1,'fff1773bbe5d4089b0e5eb358278aeb3','testnet','deactivated',1,1792800003000);
CREATE TABLE store_control_events (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  from_activation TEXT NOT NULL,
                  to_activation TEXT NOT NULL,
                  activation_epoch INTEGER NOT NULL,
                  changed_at_ms INTEGER NOT NULL
                );
INSERT INTO "store_control_events" VALUES(1,'inactive','active',1,1792800000000);
INSERT INTO "store_control_events" VALUES(2,'active','deactivated',1,1792800003000);
CREATE INDEX idx_candles_market_time
  ON candles(exchange, symbol, interval, open_time_ms);
CREATE INDEX idx_bot_runs_market
  ON bot_runs(exchange, symbol, interval, strategy_name, updated_at_ms DESC);
CREATE INDEX idx_order_events_run
                  ON order_events(run_id, seq DESC);
CREATE INDEX idx_closed_trades_run
                  ON closed_trades(run_id, seq DESC);
CREATE INDEX idx_jobs_state
                  ON jobs(state, seq);
CREATE INDEX idx_signal_inbox_state
                  ON signal_inbox(state, seq);
CREATE INDEX idx_signal_deliveries_signal
                  ON signal_deliveries(venue, category, environment, account_kind, account_id, profile_id, signal_id, seq);
CREATE INDEX idx_execution_operations_replace
                  ON execution_operations(replace_state, operation_id);
CREATE INDEX idx_execution_intents_state
                  ON execution_intents(state, seq);
CREATE INDEX idx_execution_intents_position
                  ON execution_intents(venue, category, environment, account_kind, account_id, symbol, state, seq);
CREATE INDEX idx_execution_orders_operation
                  ON execution_orders(operation_id, seq);
CREATE INDEX idx_execution_fills_cycle
                  ON execution_fills(cycle_id, seq);
CREATE INDEX idx_position_cycles_open
                  ON position_cycles(open_slot, cycle_id);
CREATE INDEX idx_margin_reservations_pool
                  ON margin_reservations(venue, environment, account_kind, account_id, pool, state, seq);
CREATE INDEX idx_execution_incidents_state
                  ON execution_incidents(state, seq);
CREATE INDEX idx_outbox_events_delivery
                  ON outbox_events(delivery, seq);
CREATE INDEX idx_order_transitions_order
                  ON order_transitions(exchange, symbol, client_order_id, seq);
DELETE FROM "sqlite_sequence";
INSERT INTO "sqlite_sequence" VALUES('segment_dirty',2);
INSERT INTO "sqlite_sequence" VALUES('order_events',2);
INSERT INTO "sqlite_sequence" VALUES('closed_trades',2);
INSERT INTO "sqlite_sequence" VALUES('jobs',11);
INSERT INTO "sqlite_sequence" VALUES('policy_revisions',7);
INSERT INTO "sqlite_sequence" VALUES('store_control_events',2);
INSERT INTO "sqlite_sequence" VALUES('execution_operations',1);
INSERT INTO "sqlite_sequence" VALUES('order_transitions',6);
COMMIT;
