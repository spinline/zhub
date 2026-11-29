import { ts } from "../tuya-catalog/import.mjs";

function expect(ok, reason) {
  if (!ok) throw new Error(reason);
}

// Only source-local constants and pure expression-bodied helpers are visible.
// Imported functions, property reads and general JavaScript are never executed.
export function sourceConstants(source) {
  const scope = new Map();
  for (const statement of source.statements) {
    if (ts.isImportDeclaration(statement) && statement.moduleSpecifier.text === "zigbee-herdsman") {
      const bindings = statement.importClause?.namedBindings;
      if (bindings && ts.isNamedImports(bindings)) for (const entry of bindings.elements) {
        if (!entry.isTypeOnly && !statement.importClause.isTypeOnly && (entry.propertyName ?? entry.name).text === "Zcl")
          scope.set(entry.name.text, {zcl: true});
      }
    }
    if (!ts.isVariableStatement(statement) || !(statement.declarationList.flags & ts.NodeFlags.Const)) continue;
    for (const declaration of statement.declarationList.declarations) {
      if (ts.isIdentifier(declaration.name) && declaration.initializer)
        scope.set(declaration.name.text, {node:declaration.initializer, scope});
    }
  }
  function visit(node) {
    let target;
    if (ts.isBinaryExpression(node) && node.operatorToken.kind >= ts.SyntaxKind.FirstAssignment &&
        node.operatorToken.kind <= ts.SyntaxKind.LastAssignment) target = node.left;
    if ((ts.isPrefixUnaryExpression(node) || ts.isPostfixUnaryExpression(node)) &&
        [ts.SyntaxKind.PlusPlusToken, ts.SyntaxKind.MinusMinusToken].includes(node.operator)) target = node.operand;
    if (ts.isDeleteExpression(node)) target = node.expression;
    if (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression) &&
        ["push","pop","splice","sort","reverse","shift","unshift","fill","copyWithin"].includes(node.expression.name.text))
      target = node.expression.expression;
    while (target && (ts.isPropertyAccessExpression(target) || ts.isElementAccessExpression(target)))
      target = target.expression;
    if (target && ts.isIdentifier(target)) scope.delete(target.text);
    ts.forEachChild(node, visit);
  }
  visit(source);
  return scope;
}

const types = new Map(Object.entries({
  BOOLEAN:0x10, BITMAP8:0x18, BITMAP16:0x19, UINT8:0x20, UINT16:0x21, UINT32:0x23,
  INT8:0x28, INT16:0x29, ENUM8:0x30,
}));

const math = new Map([
  [ts.SyntaxKind.PlusToken, (a,b) => a+b],
  [ts.SyntaxKind.MinusToken, (a,b) => a-b],
  [ts.SyntaxKind.AsteriskToken, (a,b) => a*b],
  [ts.SyntaxKind.SlashToken, (a,b) => a/b],
]);

export function staticResolver(root = new Map()) {
  let budget = 4096;
  function tick(depth) {
    expect(--budget >= 0 && depth <= 32, "static expression limit exceeded");
  }
  function expand(node, scope, depth) {
    tick(depth);
    if (!node) return {node, scope};
    if (ts.isParenthesizedExpression(node) || ts.isSatisfiesExpression(node) ||
        (ts.isAsExpression(node) && node.type.getText() === "const"))
      return expand(node.expression, scope, depth+1);
    if (ts.isIdentifier(node) && scope.has(node.text)) {
      const ref = scope.get(node.text);
      if (ref.zcl) return {node,scope};
      return expand(ref.node, ref.scope, depth+1);
    }
    if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && scope.has(node.expression.text)) {
      const ref = scope.get(node.expression.text);
      const callable = expand(ref.node, ref.scope, depth+1);
      const fn = callable.node;
      expect(fn && ts.isArrowFunction(fn) && !ts.isBlock(fn.body) && !fn.modifiers?.length &&
        fn.parameters.length === node.arguments.length, "unsupported static helper");
      const bindings = new Map(callable.scope);
      for (const [index, parameter] of fn.parameters.entries()) {
        expect(ts.isIdentifier(parameter.name) && !parameter.initializer && !parameter.dotDotDotToken &&
          !ts.isSpreadElement(node.arguments[index]), "unsupported static helper parameter");
        bindings.set(parameter.name.text, {node:node.arguments[index], scope});
      }
      return expand(fn.body, bindings, depth+1);
    }
    return {node, scope};
  }
  function value(node, scope = root, depth = 0) {
    ({node, scope} = expand(node, scope, depth));
    const next = item => value(item, scope, depth+1);
    if (node && (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node))) return node.text;
    if (node && ts.isNumericLiteral(node)) return Number(node.text);
    if (node?.kind === ts.SyntaxKind.TrueKeyword) return true;
    if (node?.kind === ts.SyntaxKind.FalseKeyword) return false;
    if (node && ts.isPrefixUnaryExpression(node) && node.operator === ts.SyntaxKind.MinusToken) {
      const operand = next(node.operand);
      expect(typeof operand === "number" && Number.isFinite(operand), "invalid numeric operand");
      return -operand;
    }
    if (node && ts.isPropertyAccessExpression(node) && ts.isPropertyAccessExpression(node.expression)
        && node.expression.name.text === "DataType" && ts.isIdentifier(node.expression.expression)
        && scope.get(node.expression.expression.text)?.zcl && types.has(node.name.text)) {
      return types.get(node.name.text);
    }
    if (node && ts.isBinaryExpression(node) && math.has(node.operatorToken.kind)) {
      const a = next(node.left), b = next(node.right);
      expect(typeof a === "number" && typeof b === "number", "non-numeric arithmetic");
      const result = math.get(node.operatorToken.kind)(a,b);
      expect(Number.isFinite(result), "non-finite arithmetic");
      return result;
    }
    if (node && ts.isArrayLiteralExpression(node)) return node.elements.flatMap(item => {
      if (!ts.isSpreadElement(item)) return [next(item)];
      const values = next(item.expression);
      expect(Array.isArray(values), "non-array static spread");
      return values;
    });
    if (node && ts.isObjectLiteralExpression(node)) {
      const entries = node.properties.flatMap(entry => {
        if (ts.isSpreadAssignment(entry)) {
          const values = next(entry.expression);
          expect(values && typeof values === "object" && !Array.isArray(values), "non-object static spread");
          return Object.entries(values);
        }
        if (ts.isShorthandPropertyAssignment(entry) && !entry.objectAssignmentInitializer) return [[entry.name.text,next(entry.name)]];
        expect(ts.isPropertyAssignment(entry) && (ts.isIdentifier(entry.name) || ts.isStringLiteral(entry.name)), "dynamic option");
        return [[entry.name.text,next(entry.initializer)]];
      });
      expect(new Set(entries.map(([name])=>name)).size === entries.length, "duplicate option");
      return Object.fromEntries(entries);
    }
    throw new Error(`unsupported expression ${node?.getText().slice(0,80)}`);
  }
  function extensions(node, scope = root, depth = 0) {
    ({node,scope}=expand(node,scope,depth));
    expect(node && ts.isArrayLiteralExpression(node), "unsupported Modern Extend list");
    return node.elements.flatMap(item => ts.isSpreadElement(item)
      ? extensions(item.expression,scope,depth+1) : [expand(item,scope,depth+1)]);
  }
  return {value, extensions};
}
