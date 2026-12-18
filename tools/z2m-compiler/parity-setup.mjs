import assert from "node:assert/strict";
import { isDeepStrictEqual } from "node:util";
import { createDevice } from "./reference-context.mjs";

export function tuyaNumericBinaryContracts(mapped, native, tuya) {
  // Match the actual datapoint converter and equality predicate. The
  // signedness of a 32-bit value cannot change equality to zero or one.
  const datapoints=mapped.meta?.tuyaDatapoints;
  if (!Array.isArray(datapoints)) return [];
  const index=mapped.fromZigbee.indexOf(tuya.fz.datapoints);
  if (index<0) return [];
  return native.features.flatMap(({key,source})=>{
    if (source.kind!=="tuya" || source.dp_type!==2 || ![0,1].includes(source.binary_on)) return [];
    const entries=datapoints.filter(entry=>entry[0]===source.dp || entry[1]===key);
    const expected=source.binary_on===0 ? tuya.valueConverter.trueFalse0 : tuya.valueConverter.trueFalse1;
    if (entries.length!==1 || entries[0].length!==3 || entries[0][0]!==source.dp ||
        entries[0][1]!==key || entries[0][2]!==expected ||
        expected?.from?.toString()!=="(v) => v === valueTrue.valueOf()") return [];
    return [{key,dp:source.dp,endpoint:source.endpoint,on:source.binary_on,converter:index}];
  });
}

export async function tuyaRegistryContract(reference, device, mapped, native, tuya) {
  const scene=native.tuya_switch_channels>0 || native.model==="TS0726" && native.features.some(f=>f.source.tuya_scene);
  if (!mapped.onEvent || typeof native.tuya_query_on_announce!=="boolean" ||
      !native.features.length || !scene && (native.features.some(feature=>feature.source.kind!=="tuya") ||
      mapped.fromZigbee.some(converter=>converter.cluster!=="manuSpecificTuya"))) return;
  const raw=await reference.findDefinition(device);
  const announce=native.tuya_query_on_announce;
  const options=announce ? {dp:true,queryOnDeviceAnnounce:true} : {dp:true};
  if (scene && announce) return;
  const known=[...tuya.modernExtend.tuyaBase(scene ? {} : options).onEvent];
  if (scene && raw?.extend?.length===3)
    known.push(...tuya.clusters.addTuyaCommonPrivateCluster().onEvent);
  const handlers=[raw?.onEvent,...(raw?.extend ?? []).flatMap(extend=>extend.onEvent ?? [])].filter(Boolean);
  if (handlers.length!==known.length || handlers.some((handler,index)=>handler.toString()!==known[index].toString())) return;
  const clusters=[], expected=[];
  const deviceFor=registrations=>({...device,addCustomCluster(name,definition){registrations.push({name,definition});}});
  const data=dev=>({device:dev,state:{},options:{},from:{},to:{},deviceExposesChanged(){
    throw new Error("Unexpected Tuya onEvent expose change");
  }});
  const probe=deviceFor(clusters);
  try {
    for (const handler of known) await handler({type:"start",data:data(deviceFor(expected))});
    await mapped.onEvent({type:"start",data:data(probe)});
    if (!isDeepStrictEqual(clusters,expected)) return;
    // Registration must not replace the MCU data cluster. Scene switches
    // also use the private enum attributes and the Tuya action command.
    if (scene) {
      const byId=new Map(clusters.map(({definition:c})=>[c.ID,c]));
      if (mapped.fromZigbee.some(f=>f.cluster==="manuSpecificTuya4")) {
        const privateCluster=byId.get(0xe000);
        if (native.inching_channels) {
          const relays=native.features.filter(f=>f.source.cluster===6 && f.source.attribute===0);
          if (native.inching_channels!==(native.tuya_switch_channels || relays.length) ||
              privateCluster?.name!=="manuSpecificTuya4" || privateCluster.attributes?.inching?.ID!==0xd003 ||
              privateCluster.attributes.inching.type!==0x42) return;
        } else if (privateCluster) return;
      }
      if (byId.size!==clusters.length || byId.get(6)?.commands?.tuyaAction?.ID!==0xfd) return;
      for (const [cluster,name,attribute] of [[6,"tuyaBacklightSwitch",0x5000],[6,"tuyaBacklightMode",0x8001],
          [0xe001,"powerOnBehavior",0xd010],[0xe001,"switchMode",0xd020],
          ...(native.tuya_switch_channels ? [[0xe001,"switchType",0xd030]] : [])]) {
        if (native.tuya_switch_channels && !native.features.some(f=>f.source.cluster===cluster && f.source.attribute===attribute)) continue;
        const info=byId.get(cluster)?.attributes?.[name];
        if (info?.ID!==attribute || info.type!==0x30 || !info.write) return;
        if (name==="tuyaBacklightMode" && !native.features.some(f=>f.key==="indicator_mode")) continue;
        const attrs=native.features.map(f=>f.source).filter(s=>s.cluster===cluster && s.attribute===attribute);
        if (!attrs.length || attrs.some(a=>a.data_type!==info.type || a.manufacturer!=null)) return;
      }
    }
    if (clusters.some(({definition})=>definition.ID===0xef00)) return;
    const events=["deviceJoined","deviceNetworkAddressChanged","deviceOptionsChanged","deviceInterview","stop"];
    if (!announce) events.push("deviceAnnounce");
    for (const type of events)
      await mapped.onEvent({type,data:data(probe)});
    if (!isDeepStrictEqual(clusters,expected)) return;
    return {verified:!announce,scope:native.tuya_switch_channels ? "tuya_switch_registry" : scene ? "tuya_scene_registry" : announce ? "tuya_dp_announce_query" : "tuya_dp_registry_only",
      clusters:clusters.map(({name,definition})=>[name,definition.ID])};
  } catch { return undefined; }
}

export async function ikeaLifecycleContract(reference, device, mapped, ikea, Zcl) {
  if (mapped.vendor!=="IKEA" || !mapped.onEvent) return;
  const raw=await reference.findDefinition(device);
  const bulb=ikea.ikeaLight().onEvent[0];
  const register=ikea.addCustomClusterManuSpecificIkeaUnknown().onEvent[0];
  const handlers=[raw?.onEvent,...(raw?.extend ?? []).flatMap(e=>e.onEvent ?? [])].filter(Boolean);
  const startup=handlers.filter(handler=>handler!==bulb);
  const announce=handlers.filter(handler=>handler===bulb);
  if (!handlers.length || announce.length>1 || startup.length>1 ||
      startup.some(handler=>handler.toString()!==register.toString())) return;
  const clusters=[];
  const probe={...device,addCustomCluster(name,cluster){clusters.push({name,cluster});}};
  await mapped.onEvent({type:"start",data:{device:probe,state:{},options:{}}});
  // A registration without attributes or commands adds no wire behavior.
  const verified=clusters.length===startup.length && clusters.every(({name,cluster})=>
    name==="manuSpecificIkeaUnknown" && cluster.ID===0xfc7c &&
    cluster.manufacturerCode===Zcl.ManufacturerCode.IKEA_OF_SWEDEN &&
    [cluster.attributes,cluster.commands,cluster.commandsResponse].every(entries=>entries && !Object.keys(entries).length));
  if (verified) return announce.length ? "announce" : "empty_cluster_registration";
}

export async function captureConfigure(mapped, fixture, topology, Zcl, addCustomCluster, readManufacturerCode, populated = false, profileFields = []) {
  const operations = [], unknownReads = [];
  const customClusters = {};
  const cluster = (key, manufacturer) => Zcl.Utils.getCluster(key, manufacturer, customClusters);
  const attr = (definition, key) => {
    if (typeof key === "object") return {id:key.ID ?? key.id, type:key.type};
    const matching = typeof key === "number" || /^\d+$/.test(key)
      ? Object.values(definition.attributes).find(attribute=>attribute.ID === Number(key))
      : definition.attributes[key];
    return {id:matching?.ID ?? Number(key), type:matching?.type};
  };
  const capture = (ep, name, key, attributes, options = {}) => {
    const definition = cluster(key, options.manufacturerCode);
    const manufacturer = options.manufacturerCode ?? null;
    for (const key of attributes) {
      const {id} = attr(definition,key);
      if (!Number.isInteger(id)) throw new Error(`Unknown attribute ${key} on cluster ${definition.ID}`);
      operations.push({kind:name,endpoint:ep,cluster:definition.ID,manufacturer,attribute:id});
    }
  };
  const resolveBinding = (ep, name, key, target) => {
    operations.push({kind:name,endpoint:ep,cluster:cluster(key).ID,target_endpoint:target.ID ?? null});
  };
  // Exercise both absent and plausible present values for the attributes with
  // defined synthetic scenarios. Every other hardware-dependent read stays open.
  const samples = {
    0x0000: {0:3,1:0x65,4:fixture.manufacturer ?? "Synthetic",5:fixture.model,7:1,0xfffe:0},
    0x0001: {0x0020:30,0x0021:180},
    0x0006: {0:1,0x4003:0xff},
    0x0008: {0:125},
    0x0300: {3:29800,4:24400,7:250,0x400a:0x1f,0x400b:153,0x400c:500},
    0x0400: {0:10000},
    0x0402: {0:2150},
    0x0403: {0:1013},
    0x0405: {0:5000},
    0x0406: {0:1},
    0x0408: {0:3200},
    0x040d: {0:0.0004},
    0x0702: {0:1000},
    0x0b04: {0x0505:230,0x0508:2,0x050b:400},
  };
  function catalogSample(endpoint, clusterId, id, manufacturer) {
    const field = profileFields.find(field=>field.zcl?.cluster === clusterId && field.zcl.attribute === id &&
      (field.zcl.manufacturer ?? null) === (manufacturer ?? null) &&
      (field.zcl.endpoint == null || field.zcl.endpoint === endpoint));
    if (!field) return undefined;
    const kind = field.kind;
    if (fixture.model==="TRVZB" && clusterId===0xfc11) {
      if (kind?.type==="binary") return kind.off ?? 0;
      if (field.zcl.data_type===0x21 && kind?.type==="number" && kind.min==null) return 120;
    }
    if (kind?.type === "enum") return kind.options?.[0]?.raw;
    if (kind?.type === "number" && Number.isFinite(kind.min)) return Math.trunc(kind.min*(kind.divisor ?? 1));
  }
  const stored = new Map();
  const hooks = {
    supportsInputCluster(key) {return this.inputClusters.includes(cluster(key).ID);},
    supportsOutputCluster(key) {return this.outputClusters.includes(cluster(key).ID);},
    getInputClusters() {return this.inputClusters.map(key=>cluster(key));},
    getOutputClusters() {return this.outputClusters.map(key=>cluster(key));},
    getClusterAttributeValue(key, name) {
      return stored.get(JSON.stringify([this.ID,cluster(key).ID,name]));
    },
    saveClusterAttributeKeyValue(key, attributes) {
      for (const [name, value] of Object.entries(attributes)) stored.set(JSON.stringify([this.ID,cluster(key).ID,name]),value);
    },
    save() {},
    async bind(key, target) {resolveBinding(this.ID,"bind",key,target);},
    async unbind(key, target) {resolveBinding(this.ID,"unbind",key,target);},
    async configureReporting(key, fields, options = {}) {
      const definition = cluster(key, options.manufacturerCode);
      const manufacturerCode = readManufacturerCode(definition,fields,options);
      for (const field of fields) {
        const {id,type} = attr(definition,field.attribute);
        if (!Number.isInteger(id) || !Number.isInteger(type)) throw new Error("Unknown reporting attribute/type");
        // Compare the actual wire integer/float after Herdsman serialization.
        // The converter can pass fractional thresholds for integer ZCL attributes.
        const payload = [{direction:0,attrId:id,dataType:type,minRepIntval:field.minimumReportInterval,
          maxRepIntval:field.maximumReportInterval,repChange:field.reportableChange}];
        const frame = Zcl.Frame.create(Zcl.FrameType.GLOBAL,Zcl.Direction.CLIENT_TO_SERVER,false,
          manufacturerCode,0,"configReport",definition,payload,customClusters);
        const wire = frame.toBuffer();
        const [encoded] = Zcl.Frame.fromBuffer(definition.ID,Zcl.Header.fromBuffer(wire),wire,customClusters).payload;
        operations.push({kind:"report",endpoint:this.ID,cluster:definition.ID,manufacturer:manufacturerCode ?? null,
          attribute:id,data_type:type,min:encoded.minRepIntval,max:encoded.maxRepIntval,
          change:encoded.repChange ?? null});
      }
    },
    async read(key, attributes, options) {
      const definition = cluster(key, options?.manufacturerCode);
      const manufacturerCode = readManufacturerCode(definition,attributes,options);
      capture(this.ID,"read",key,attributes,{...options,manufacturerCode});
      const result = {};
      for (const name of attributes) {
        const id = attr(definition,name).id;
        const descriptor = Object.values(definition.attributes).find(attribute=>attribute.ID === id);
        if (/(multiplier|divisor)$/i.test(descriptor?.name ?? "")) result[name] = 10;
        else {
          const value = samples[definition.ID]?.[id] ?? catalogSample(this.ID,definition.ID,id,manufacturerCode);
          if (value === undefined) unknownReads.push({endpoint:this.ID,cluster:definition.ID,attribute:id});
          else if (populated) result[name] = value;
        }
      }
      this.saveClusterAttributeKeyValue(key,result);
      return result;
    },
    async write(key, attributes, options = {}) {
      const definition = cluster(key, options.manufacturerCode);
      for (const [name, value] of Object.entries(attributes)) {
        const descriptor = attr(definition,name);
        operations.push({kind:"write",endpoint:this.ID,cluster:definition.ID,
          manufacturer:options.manufacturerCode ?? null,attribute:descriptor.id,data_type:value?.type ?? descriptor.type,
          value:value?.value ?? value});
      }
    },
    async command(key, name, payload, options = {}) {
      const definition = cluster(key, options.manufacturerCode);
      operations.push({kind:"command",endpoint:this.ID,cluster:definition.ID,
        manufacturer:options.manufacturerCode ?? null,command:Zcl.Utils.getClusterCommand(definition,name).ID,payload});
    },
  };
  const device = createDevice(fixture, topology, hooks, customClusters);
  // Real herdsman merges custom definitions into standard clusters.
  device.addCustomCluster = addCustomCluster;
  // Some tuyaBase setups read private attributes before any bind. Merge
  // the real start registrations before resolving names or encoding reads.
  if (mapped.onEvent && (fixture.tuya_switch_channels>0 || (mapped.vendor==="Philips" && ["RDM001","RDM004","9290030171"].includes(fixture.model)) ||
      (mapped.vendor==="SONOFF" && ["SNZB-02P","SNZB-02D","TRVZB"].includes(fixture.model)))) {
    await mapped.onEvent({type:"start",data:{device,state:{},options:{}}});
  }
  // Zhub's coordinator application endpoint, also used by the Rust binding plan.
  const coordinator = {ID:1,deviceIeeeAddress:"0x00124b0000000002"};
  let error;
  if (mapped.configure) {
    let timer;
    try {
      await Promise.race([
        mapped.configure(device,coordinator,mapped),
        new Promise((_,reject)=>{timer=setTimeout(()=>reject(new Error("Mock configure deadline")), 750);}),
      ]);
    } catch (failure) {error = failure.message;}
    finally {clearTimeout(timer);}
  }
  return {operations,unknownReads,error,customClusters,meterAttributes:Object.fromEntries(
    [...stored].filter(([key])=>/(Multiplier|Divisor)"\]$/i.test(key)),
  )};
}

function orderMatters(first, next) {
  if (first.endpoint !== next.endpoint || first.cluster !== next.cluster) return false;
  if ([first.kind,next.kind].every(kind=>["bind","unbind","report"].includes(kind)))
    return first.kind !== "report" || next.kind !== "report" || first.attribute === next.attribute;
  if (first.kind === "command" || next.kind === "command") return true;
  return (first.kind === "write" || next.kind === "write") && first.attribute === next.attribute &&
    first.manufacturer === next.manufacturer;
}

export function compareSetup(expected, native, Zcl) {
  const normalized = native.map(operation => {
    if (operation.kind === "factor_read") return {...operation,kind:"read"};
    if (operation.kind === "report" && !Zcl.Utils.isAnalogDataType(operation.data_type)) return {...operation,change:null};
    return operation;
  });
  const remaining = new Set(normalized.keys()), missing = [], matched = [], orderDifferences = [];
  const bindings = new Set(), redundantBindings = [];
  for (const operation of expected.operations) {
    const binding = JSON.stringify([operation.endpoint,operation.cluster,operation.target_endpoint]);
    if (operation.kind === "unbind") bindings.delete(binding);
    if (operation.kind === "bind" && bindings.has(binding)) {
      // Identical ZDO bind requests are idempotent with a successful first bind.
      // Keep their evidence and compare the first occurrence's order.
      redundantBindings.push(operation);
      continue;
    }
    if (operation.kind === "bind") bindings.add(binding);
    const index = [...remaining].find(index=>isDeepStrictEqual(normalized[index],operation));
    if (index === undefined) missing.push(operation);
    else {
      for (const [previousIndex, previous] of matched)
        if (previousIndex > index && orderMatters(previous,operation)) orderDifferences.push({first:previous,then:operation});
      matched.push([index,operation]);
      remaining.delete(index);
    }
  }
  const additional = [...remaining].map(index=>normalized[index]);
  const changes = additional.filter(operation=>operation.kind !== "read");
  // The two Tuya initialization reads straddle the binding operations.
  // Merely finding the same set of attributes cannot prove this sequence.
  const magic=[4,0,1,5,7,65534].map(attribute=>({kind:"read",endpoint:1,cluster:0,manufacturer:null,attribute}));
  const binds=expected.operations.filter(op=>op.kind==="bind");
  if (binds.length && isDeepStrictEqual(expected.operations,[...magic,...binds,...magic]) &&
      !isDeepStrictEqual(normalized.filter(op=>op.kind==="bind" || op.kind==="read" && op.cluster===0 &&
        magic.some(read=>read.attribute===op.attribute)),expected.operations))
    orderDifferences.push({first:magic[0],then:binds[0],reason:"Tuya initialization must bracket all bindings"});
  const status = expected.error ? "incomplete" : missing.length || changes.length || orderDifferences.length ? "different" :
    expected.unknownReads.length ? "incomplete" : expected.operations.length || changes.length ? "sampled_match" : "not_applicable";
  const classified = changes.map(operation=>({
    operation,
    category:operation.kind === "ias_enroll" ? "controller_interview_scope" :
      operation.kind === "command" && operation.cluster === 0xef00 && operation.command === 3 ? "zhub_initial_state_query" : "unclassified",
  }));
  return {status,matched:matched.map(([,operation])=>operation),missing,additional,order_differences:orderDifferences,
    redundant_reference_bindings:redundantBindings,classified_additional:classified,
    upstream_operations:expected.operations,native_operations:native,unknown_reads:expected.unknownReads,error:expected.error ?? null};
}

export function tuyaSnapshotEndpoint(setup) {
  if (setup?.status!=="different" || setup.error || setup.unknown_reads?.length!==0 ||
      setup.missing?.length!==0 || setup.order_differences?.length!==0 || setup.classified_additional?.length!==1) return;
  const [{operation,category}]=setup.classified_additional;
  if (category!=="zhub_initial_state_query" || operation.kind!=="command" ||
      operation.cluster!==0xef00 || operation.command!==3 || operation.manufacturer!==null ||
      Object.keys(operation.payload).length || !Number.isInteger(operation.endpoint)) return;
  if (setup.populated && tuyaSnapshotEndpoint(setup.populated)!==operation.endpoint) return;
  return operation.endpoint;
}

// Device configure callbacks omit enrollment. Capture the reference
// controller's interview on an isolated synthetic IAS endpoint.
export async function captureLegacyIasInterview(Device, endpointId) {
  const coordinator = {ieeeAddr:"0x0102030405060708",endpoints:[{ID:1}]};
  const capture = async (scenario, reads) => {
    const operations=[];
    const endpoint={
      ID:endpointId,
      async updateSimpleDescriptor() {},
      supportsInputCluster:cluster=>cluster==="ssIasZone",
      async read(cluster,attributes) {
        operations.push({kind:"read",cluster,attributes});
        if (!reads.length) throw new Error("Unexpected IAS read");
        return reads.shift();
      },
      async write(cluster,attributes) { operations.push({kind:"write",cluster,attributes}); },
      async command(cluster,command,payload) { operations.push({kind:"command",cluster,command,payload}); },
    };
    const device={_manufacturerID:1,manufacturerID:1,_type:"EndDevice",
      ieeeAddr:"0x00124b0000000001",endpoints:[endpoint],_endpoints:[endpoint],
      async updateActiveEndpoints() {}};
    await Device.prototype.interviewInternal.call(device,false);
    assert.equal(reads.length,0,"Reference skipped an IAS readback");
    return {scenario,operations};
  };
  const byType=Device.byType;
  Device.byType=type=>type==="Coordinator" ? [coordinator] : [];
  try {
    const enrolled={zoneState:1,iasCieAddr:coordinator.ieeeAddr};
    const pending={zoneState:0,iasCieAddr:coordinator.ieeeAddr};
    return [
      await capture("already_enrolled",[enrolled]),
      await capture("initial_enrollment",[{zoneState:0},enrolled]),
      await capture("wrong_coordinator",[{zoneState:1,iasCieAddr:"0x0000000000000000"},enrolled]),
      await capture("delayed_confirmation",[{zoneState:0},pending,enrolled]),
    ];
  } finally {
    Device.byType=byType;
  }
}

// Keep the default upstream comparison intact. Independently replay the
// optional Zigbee2MQTT reporting policy used for Zhub availability.
export async function verifyHueReporting(native, setup, reporting, Zcl, Zdo) {
  const [ep]=native.endpoints;
  if (native.endpoints.length!==1 || ep.id!==11 || !ep.in_clusters.includes(0xfc03) ||
      setup.status!=="different" || setup.error || setup.populated || setup.unknown_reads.length ||
      setup.missing.length || setup.order_differences.length ||
      setup.upstream_operations.some(op=>op.kind!=="read")) return;
  const plans=[[6,"onOff",0],[8,"brightness",1]];
  if (ep.in_clusters.includes(768)) plans.push([768,"colorTemperature",1]);
  const wires=[], operations=[];
  for (const [cluster,method,min] of plans) {
    const target={ID:1};
    const definition=Zcl.Utils.getCluster(cluster);
    const wire={endpoint:ep.id,cluster};
    const endpoint={
      async bind(name,to) {
        assert.equal(Zcl.Utils.getCluster(name).ID,cluster);
        wire.bind=[...Zdo.Buffalo.buildRequest(false,Zdo.ClusterId.BIND_REQUEST,
          "0x0102030405060708",ep.id,cluster,3,"0x1112131415161718",0,to.ID)];
        operations.push({kind:"bind",cluster,endpoint:ep.id,target_endpoint:to.ID});
      },
      async configureReporting(name,fields) {
        assert.equal(fields.length,1);
        assert.equal(Zcl.Utils.getCluster(name).ID,cluster);
        const [f]=fields, attr=definition.attributes[f.attribute];
        const payload=[{direction:0,attrId:attr.ID,dataType:attr.type,minRepIntval:f.minimumReportInterval,
          maxRepIntval:f.maximumReportInterval,repChange:f.reportableChange}];
        wire.configure=[...Zcl.Frame.create(0,0,false,undefined,7,"configReport",definition,payload,{}).toBuffer()];
        operations.push({kind:"report",cluster,endpoint:ep.id,manufacturer:null,attribute:attr.ID,
          data_type:attr.type,min:f.minimumReportInterval,max:f.maximumReportInterval,
          change:Zcl.Utils.isAnalogDataType(attr.type)?f.reportableChange:null});
      },
    };
    await reporting.bind(endpoint,target,[definition.name]);
    await reporting[method](endpoint,{min,max:300});
    wires.push(wire);
  }
  if (isDeepStrictEqual(wires,native.reporting_wire) &&
      isDeepStrictEqual(operations,setup.additional.filter(op=>op.kind!=="read")))
    return {scope:"optional_availability_reporting",strict_status:"different",operations,wires};
}

// Require the unmodified default Configure trace as well as the independently
// generated herdsman bytes. Extra reads must remain read-only on this endpoint.
export function hueAvailabilityVerified(row) {
  const s=row.setup, proof=s?.reporting_comparison;
  if (row.vendor!=="Philips" || proof?.scope!=="optional_availability_reporting" ||
      s.status!=="different" || s.error || s.populated || s.unknown_reads.length ||
      s.order_differences.length || s.missing.length || s.scenarios.absent!=="different" ||
      s.scenarios.populated!=="different" || !isDeepStrictEqual(s.matched,s.upstream_operations) ||
      s.matched.some(op=>op.kind!=="read" || op.endpoint!==11 || op.manufacturer!==null) ||
      s.additional.some(op=>op.endpoint!==11 || op.kind==="read" && op.manufacturer!==null)) return false;
  const ct=row.exposes?.matching.some(item=>item.feature.mqtt_property==="color_temp");
  const specs=[[6,0,16,0,[]],[8,0,32,1,[1]]];
  if (ct) specs.push([768,7,33,1,[1,0]]);
  const ops=[], wires=[];
  for (const [cluster,attribute,data_type,min,delta] of specs) {
    ops.push({kind:"bind",endpoint:11,cluster,target_endpoint:1},
      {kind:"report",endpoint:11,cluster,attribute,data_type,min,max:300,manufacturer:null,change:delta[0]??null});
    wires.push({endpoint:11,cluster,bind:[8,7,6,5,4,3,2,1,11,cluster&255,cluster>>8,3,24,23,22,21,20,19,18,17,1],
      configure:[0,7,6,0,attribute,0,data_type,min,0,44,1,...delta]});
  }
  return isDeepStrictEqual(proof.operations,ops) && isDeepStrictEqual(proof.wires,wires) &&
    isDeepStrictEqual(s.additional.filter(op=>op.kind!=="read"),ops);
}

// Use the upstream event handler synchronously with a deterministic clock.
// No awaits while the clock is substituted.
export async function valveLifecycle(mapped, device, native, custom, handlers, registration, addCustomCluster) {
  if (handlers.length!==3 || handlers.slice(0,2).some(f=>f.toString()!==registration.toString())) return {verified:false,reason:"handler identity"};
  const added={}, merged={};
  const probe={...device,customClusters:merged,_customClusters:merged,customReadResponse:undefined,addCustomCluster(name,c){
    assert(!added[name]); added[name]=structuredClone(c); addCustomCluster.call(this,name,c);
  }};
  const data={device:probe,state:{},options:{}};
  for (const type of ["deviceJoined","deviceAnnounce","deviceNetworkAddressChanged","deviceOptionsChanged","deviceInterview","stop"])
    await mapped.onEvent({type,data});
  if (Object.keys(added).length || probe.customReadResponse) return {verified:false,reason:"unexpected registration"};
  await mapped.onEvent({type:"start",data});
  if (!isDeepStrictEqual(merged,custom) || typeof probe.customReadResponse!=="function" ||
      Object.keys(added).length!==2 || added.hvacThermostat?.ID!==513 || added.customSonoffTrvzb?.ID!==64529) return {verified:false,reason:"merged cluster definition"};
  for (const cluster of Object.values(added)) {
    if (Object.keys(cluster.commands).length || Object.keys(cluster.commandsResponse).length) return {verified:false,reason:"cluster commands"};
    for (const a of Object.values(cluster.attributes)) {
      if (cluster.ID===64529 && [8192,8193].includes(a.ID) && a.type===32) continue;
      if (!native.features.some(({source:s})=>s.endpoint===1 && s.cluster===cluster.ID &&
        s.attribute===a.ID && s.data_type===a.type && s.manufacturer===(a.manufacturerCode??null))) return {verified:false,reason:"attribute mapping"};
    }
  }
  const replies=[], endpoint={async readResponse(...args){replies.push(args);}};
  const frame={isCluster:name=>name==="genTime",header:{transactionSequenceNumber:42}};
  if (probe.customReadResponse({isCluster:()=>false},endpoint)!==false || replies.length) return {verified:false,reason:"non-time response"};
  const RealDate=globalThis.Date;
  if (!isDeepStrictEqual(native.time_checks.map(c=>c.offset),[-18000,0,10800])) return {verified:false,reason:"offset coverage"};
  for (const {offset,wire} of native.time_checks) {
    try {
      globalThis.Date=class extends RealDate {
        static now() {return 1700000000000;}
        getTimezoneOffset(){return -offset/60;}
      };
      if (probe.customReadResponse(frame,endpoint)!==true) return {verified:false,reason:"time request"};
    } finally { globalThis.Date=RealDate; }
    if (replies.length!==1) return {verified:false,reason:"reply count"};
    const [name,seq,payload]=replies.pop();
    if (name!=="genTime" || seq!==42 || payload.time!==1700000000 || payload.localTime!==1700000000+offset) return {verified:false,reason:"epoch or offset"};
    const u32=n=>[n&255,(n>>>8)&255,(n>>>16)&255,n>>>24];
    if (!isDeepStrictEqual(wire,[0,0,0,226,...u32(payload.time),7,0,0,35,...u32(payload.localTime)])) return {verified:false,reason:"time payload"};
  }
  return {verified:true,scope:"sonoff_cluster_registration_and_time_pair",offsets:native.time_checks.map(c=>c.offset)};
}

// Explain differences without turning missed writes or repeat reads into matches.
export function commissioningEvidence(row) {
  const s=row.setup;
  if (!s || s.status!=="different" || s.error || s.populated || s.unknown_reads?.length!==0 ||
      s.order_differences?.length!==0 || s.scenarios?.absent!=="different" || s.scenarios.populated!=="different") return;
  const same=(a,b)=>isDeepStrictEqual(a,b);
  if (row.vendor==="Philips" && row.reference?.model==="929003017102") {
    const mode={endpoint:1,cluster:0,attribute:52,manufacturer:4107};
    if (same(s.missing,[{...mode,kind:"write",data_type:48,value:0}]) &&
        s.additional.every(op=>op.kind==="read") && s.additional.some(op=>same(op,{...mode,kind:"read"})) &&
        !s.native_operations.some(op=>op.kind==="write"))
      return "Zhub reads the installed switch mode. The reference writes single_rocker on Configure. This difference preserves dual switches.";
  }
  if (row.vendor==="SONOFF" && row.model==="TRVZB" &&
      s.upstream_operations.every(op=>["bind","report","read"].includes(op.kind))) {
    const ids=[0,0x6000,0x6002,0x6003,0x6004,0x6005,0x6006,0x6007,0x600e];
    const reads=ids.map(attribute=>({kind:"read",cluster:64529,attribute,endpoint:1,manufacturer:null}));
    if (s.missing.length===reads.length && reads.every(read=>
        s.missing.filter(op=>same(op,read)).length===1 &&
        s.upstream_operations.filter(op=>same(op,read)).length===2 &&
        s.native_operations.filter(op=>same(op,read)).length===1))
      return "All nine missing reads are repeated reads of the same attributes. Zhub requests each once. Extra reporting and binding remain strict differences.";
  }
}

// Compare mandatory operations and independently reconstruct every additional
// reporting record. Do not mutate the strict Configure comparison.
export function sleepySetupContract(row,inbound,outbound) {
  const s=row.setup;
  if (!commissioningEvidence(row) || !s.reporting_wire?.length ||
      !isDeepStrictEqual(s.upstream_operations.filter(op=>op.kind!=="read" && op.kind!=="write"),
        s.matched.filter(op=>op.kind!=="read"))) return;
  const bind=cluster=>({kind:"bind",endpoint:1,cluster,target_endpoint:1});
  const report=(cluster,attribute,data_type,min,max,change)=>({
    kind:"report",endpoint:1,cluster,attribute,data_type,min,max,change,manufacturer:null});
  const valve=row.vendor==="SONOFF" && row.model==="TRVZB";
  const battery=valve?report(1,33,32,3600,21600,2):report(1,33,32,3600,65000,0);
  const mandatory=valve?[bind(513),report(513,0,41,0,3600,10),report(513,18,41,0,3600,10),
    report(513,28,48,10,3600,0)]:[bind(1),bind(6),bind(64512),battery];
  const native=valve?[bind(1),battery,...mandatory,report(513,41,25,0,3600,0),bind(32)]:
    [bind(1),battery,bind(6),bind(64512)];
  if (!isDeepStrictEqual(s.native_operations.filter(op=>op.kind!=="read"),native) ||
      !isDeepStrictEqual(s.matched.filter(op=>op.kind!=="read"),
        mandatory.map(op=>op.data_type===48?{...op,change:null}:op))) return;
  const le=n=>[n&255,n>>8];
  const wires=(valve?[1,513]:[1]).map(cluster=>({
    cluster,endpoint:1,bind:[8,7,6,5,4,3,2,1,1,...le(cluster),3,24,23,22,21,20,19,18,17,1],
    configure:[0,7,6,...native.filter(op=>op.cluster===cluster && op.kind==="report").flatMap(op=>
      [0,...le(op.attribute),op.data_type,...le(op.min),...le(op.max),
        ...(op.data_type===32?[op.change]:op.data_type===41?le(op.change):[])])],
  }));
  if (!isDeepStrictEqual(wires,s.reporting_wire)) return;
  if (valve) {
    if (row.lifecycle_validation?.verified!==true ||
        row.lifecycle_validation.scope!=="sonoff_cluster_registration_and_time_pair") return;
    // No intervening mutating operation is permitted between duplicate reads.
    const first=s.upstream_operations.findIndex(op=>op.kind==="read");
    if (first<0 || s.upstream_operations.slice(first).some(op=>op.kind!=="read")) return;
    const reads=s.native_operations.filter(op=>op.kind==="read");
    if (reads.some(op=>op.endpoint!==1 || op.manufacturer!==null ||
        ![0,1,513,64529].includes(op.cluster))) return;
    return {scope:"thermostat_reporting_and_coalesced_reads",strict_status:"different",
      repeated_reads:s.missing.length,extra_bindings:[1,32],extra_reporting:[33,41]};
  }
  // The default is an explicit selectable mode. Never reset an installed
  // dual switch as a side effect of interview. Validate GET, both inbound
  // paths, and every SET against the reference and the Signify wire format.
  const modes=["single_rocker","single_push_button","dual_rocker","dual_push_button"];
  const frame=(command,payload)=>[{endpoint:1,cluster:0,frame_type:0,manufacturer:4107,command,payload}];
  const matches=(test,frames)=>test.status==="matched" && isDeepStrictEqual(test.actual?.frames,frames) &&
    isDeepStrictEqual(test.expected?.frames,frames);
  if (!outbound.some(t=>t.read_key==="device_mode" && matches(t,frame(0,[52,0])))) return;
  for (const [raw,mode] of modes.entries()) {
    if (!outbound.some(t=>t.message?.device_mode===mode && matches(t,frame(2,[52,0,48,raw])))) return;
    for (const read of [false,true]) {
      if (!inbound.some(t=>t.endpoint===1 && t.cluster===0 && t.status==="matched" && t.input===raw &&
          t.message_type===(read?"readResponse":"attributeReport") &&
          isDeepStrictEqual(t.data.slice(0,3),[28,11,16]) &&
          isDeepStrictEqual(t.data.slice(4),[read?1:10,52,0,...(read?[0]:[]),48,raw]) &&
          isDeepStrictEqual(t.actual,{device_mode:mode}) && isDeepStrictEqual(t.expected,t.actual))) return;
    }
  }
  return {scope:"hue_preserve_installed_mode",strict_status:"different",explicit_modes:modes,
    automatic_reset:false,reference_default:"single_rocker"};
}
