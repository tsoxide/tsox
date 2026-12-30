// One entry per file of `helpers/`.
pub(crate) const HELPERS: &[(&str, &str)] = &[
    ("AwaitValue", include_str!("../helpers/AwaitValue.js")),
    ("OverloadYield", include_str!("../helpers/OverloadYield.js")),
    (
        "arrayLikeToArray",
        include_str!("../helpers/arrayLikeToArray.js"),
    ),
    (
        "arrayWithHoles",
        include_str!("../helpers/arrayWithHoles.js"),
    ),
    (
        "arrayWithoutHoles",
        include_str!("../helpers/arrayWithoutHoles.js"),
    ),
    (
        "assertClassBrand",
        include_str!("../helpers/assertClassBrand.js"),
    ),
    (
        "assertThisInitialized",
        include_str!("../helpers/assertThisInitialized.js"),
    ),
    (
        "asyncGeneratorDelegate",
        include_str!("../helpers/asyncGeneratorDelegate.js"),
    ),
    ("asyncIterator", include_str!("../helpers/asyncIterator.js")),
    (
        "asyncToGenerator",
        include_str!("../helpers/asyncToGenerator.js"),
    ),
    (
        "awaitAsyncGenerator",
        include_str!("../helpers/awaitAsyncGenerator.js"),
    ),
    ("callSuper", include_str!("../helpers/callSuper.js")),
    ("checkInRHS", include_str!("../helpers/checkInRHS.js")),
    (
        "checkPrivateRedeclaration",
        include_str!("../helpers/checkPrivateRedeclaration.js"),
    ),
    (
        "classApplyDescriptorDestructureSet",
        include_str!("../helpers/classApplyDescriptorDestructureSet.js"),
    ),
    (
        "classApplyDescriptorGet",
        include_str!("../helpers/classApplyDescriptorGet.js"),
    ),
    (
        "classApplyDescriptorSet",
        include_str!("../helpers/classApplyDescriptorSet.js"),
    ),
    (
        "classCallCheck",
        include_str!("../helpers/classCallCheck.js"),
    ),
    (
        "classCheckPrivateStaticAccess",
        include_str!("../helpers/classCheckPrivateStaticAccess.js"),
    ),
    (
        "classCheckPrivateStaticFieldDescriptor",
        include_str!("../helpers/classCheckPrivateStaticFieldDescriptor.js"),
    ),
    (
        "classExtractFieldDescriptor",
        include_str!("../helpers/classExtractFieldDescriptor.js"),
    ),
    (
        "classNameTDZError",
        include_str!("../helpers/classNameTDZError.js"),
    ),
    (
        "classPrivateFieldDestructureSet",
        include_str!("../helpers/classPrivateFieldDestructureSet.js"),
    ),
    (
        "classPrivateFieldGet",
        include_str!("../helpers/classPrivateFieldGet.js"),
    ),
    (
        "classPrivateFieldGet2",
        include_str!("../helpers/classPrivateFieldGet2.js"),
    ),
    (
        "classPrivateFieldInitSpec",
        include_str!("../helpers/classPrivateFieldInitSpec.js"),
    ),
    (
        "classPrivateFieldLooseBase",
        include_str!("../helpers/classPrivateFieldLooseBase.js"),
    ),
    (
        "classPrivateFieldLooseKey",
        include_str!("../helpers/classPrivateFieldLooseKey.js"),
    ),
    (
        "classPrivateFieldSet",
        include_str!("../helpers/classPrivateFieldSet.js"),
    ),
    (
        "classPrivateFieldSet2",
        include_str!("../helpers/classPrivateFieldSet2.js"),
    ),
    (
        "classPrivateGetter",
        include_str!("../helpers/classPrivateGetter.js"),
    ),
    (
        "classPrivateMethodGet",
        include_str!("../helpers/classPrivateMethodGet.js"),
    ),
    (
        "classPrivateMethodInitSpec",
        include_str!("../helpers/classPrivateMethodInitSpec.js"),
    ),
    (
        "classPrivateMethodSet",
        include_str!("../helpers/classPrivateMethodSet.js"),
    ),
    (
        "classPrivateSetter",
        include_str!("../helpers/classPrivateSetter.js"),
    ),
    (
        "classStaticPrivateFieldDestructureSet",
        include_str!("../helpers/classStaticPrivateFieldDestructureSet.js"),
    ),
    (
        "classStaticPrivateFieldSpecGet",
        include_str!("../helpers/classStaticPrivateFieldSpecGet.js"),
    ),
    (
        "classStaticPrivateFieldSpecSet",
        include_str!("../helpers/classStaticPrivateFieldSpecSet.js"),
    ),
    (
        "classStaticPrivateMethodGet",
        include_str!("../helpers/classStaticPrivateMethodGet.js"),
    ),
    (
        "classStaticPrivateMethodSet",
        include_str!("../helpers/classStaticPrivateMethodSet.js"),
    ),
    ("construct", include_str!("../helpers/construct.js")),
    ("createClass", include_str!("../helpers/createClass.js")),
    (
        "createForOfIteratorHelper",
        include_str!("../helpers/createForOfIteratorHelper.js"),
    ),
    (
        "createForOfIteratorHelperLoose",
        include_str!("../helpers/createForOfIteratorHelperLoose.js"),
    ),
    ("createSuper", include_str!("../helpers/createSuper.js")),
    ("decorate", include_str!("../helpers/decorate.js")),
    (
        "decorateMetadata",
        include_str!("../helpers/decorateMetadata.js"),
    ),
    ("decorateParam", include_str!("../helpers/decorateParam.js")),
    ("defaults", include_str!("../helpers/defaults.js")),
    (
        "defineAccessor",
        include_str!("../helpers/defineAccessor.js"),
    ),
    (
        "defineEnumerableProperties",
        include_str!("../helpers/defineEnumerableProperties.js"),
    ),
    (
        "defineProperty",
        include_str!("../helpers/defineProperty.js"),
    ),
    ("dispose", include_str!("../helpers/dispose.js")),
    ("extends", include_str!("../helpers/extends.js")),
    ("get", include_str!("../helpers/get.js")),
    (
        "getPrototypeOf",
        include_str!("../helpers/getPrototypeOf.js"),
    ),
    ("identity", include_str!("../helpers/identity.js")),
    (
        "importDeferProxy",
        include_str!("../helpers/importDeferProxy.js"),
    ),
    ("inherits", include_str!("../helpers/inherits.js")),
    ("inheritsLoose", include_str!("../helpers/inheritsLoose.js")),
    (
        "initializerDefineProperty",
        include_str!("../helpers/initializerDefineProperty.js"),
    ),
    (
        "initializerWarningHelper",
        include_str!("../helpers/initializerWarningHelper.js"),
    ),
    ("instanceof", include_str!("../helpers/instanceof.js")),
    (
        "interopRequireDefault",
        include_str!("../helpers/interopRequireDefault.js"),
    ),
    (
        "interopRequireWildcard",
        include_str!("../helpers/interopRequireWildcard.js"),
    ),
    (
        "isNativeFunction",
        include_str!("../helpers/isNativeFunction.js"),
    ),
    (
        "isNativeReflectConstruct",
        include_str!("../helpers/isNativeReflectConstruct.js"),
    ),
    (
        "iterableToArray",
        include_str!("../helpers/iterableToArray.js"),
    ),
    (
        "iterableToArrayLimit",
        include_str!("../helpers/iterableToArrayLimit.js"),
    ),
    (
        "maybeArrayLike",
        include_str!("../helpers/maybeArrayLike.js"),
    ),
    ("newArrowCheck", include_str!("../helpers/newArrowCheck.js")),
    (
        "nonIterableRest",
        include_str!("../helpers/nonIterableRest.js"),
    ),
    (
        "nonIterableSpread",
        include_str!("../helpers/nonIterableSpread.js"),
    ),
    (
        "nullishReceiverError",
        include_str!("../helpers/nullishReceiverError.js"),
    ),
    (
        "objectDestructuringEmpty",
        include_str!("../helpers/objectDestructuringEmpty.js"),
    ),
    ("objectSpread", include_str!("../helpers/objectSpread.js")),
    ("objectSpread2", include_str!("../helpers/objectSpread2.js")),
    (
        "objectWithoutProperties",
        include_str!("../helpers/objectWithoutProperties.js"),
    ),
    (
        "objectWithoutPropertiesLoose",
        include_str!("../helpers/objectWithoutPropertiesLoose.js"),
    ),
    (
        "possibleConstructorReturn",
        include_str!("../helpers/possibleConstructorReturn.js"),
    ),
    ("readOnlyError", include_str!("../helpers/readOnlyError.js")),
    ("set", include_str!("../helpers/set.js")),
    (
        "setFunctionName",
        include_str!("../helpers/setFunctionName.js"),
    ),
    (
        "setPrototypeOf",
        include_str!("../helpers/setPrototypeOf.js"),
    ),
    (
        "skipFirstGeneratorNext",
        include_str!("../helpers/skipFirstGeneratorNext.js"),
    ),
    ("slicedToArray", include_str!("../helpers/slicedToArray.js")),
    ("superPropBase", include_str!("../helpers/superPropBase.js")),
    ("superPropGet", include_str!("../helpers/superPropGet.js")),
    ("superPropSet", include_str!("../helpers/superPropSet.js")),
    (
        "taggedTemplateLiteral",
        include_str!("../helpers/taggedTemplateLiteral.js"),
    ),
    (
        "taggedTemplateLiteralLoose",
        include_str!("../helpers/taggedTemplateLiteralLoose.js"),
    ),
    ("tdz", include_str!("../helpers/tdz.js")),
    ("temporalRef", include_str!("../helpers/temporalRef.js")),
    (
        "temporalUndefined",
        include_str!("../helpers/temporalUndefined.js"),
    ),
    ("toArray", include_str!("../helpers/toArray.js")),
    (
        "toConsumableArray",
        include_str!("../helpers/toConsumableArray.js"),
    ),
    ("toPrimitive", include_str!("../helpers/toPrimitive.js")),
    ("toPropertyKey", include_str!("../helpers/toPropertyKey.js")),
    ("toSetter", include_str!("../helpers/toSetter.js")),
    ("typeof", include_str!("../helpers/typeof.js")),
    (
        "unsupportedIterableToArray",
        include_str!("../helpers/unsupportedIterableToArray.js"),
    ),
    ("using", include_str!("../helpers/using.js")),
    ("usingCtx", include_str!("../helpers/usingCtx.js")),
    (
        "wrapAsyncGenerator",
        include_str!("../helpers/wrapAsyncGenerator.js"),
    ),
    (
        "wrapNativeSuper",
        include_str!("../helpers/wrapNativeSuper.js"),
    ),
    ("wrapRegExp", include_str!("../helpers/wrapRegExp.js")),
    (
        "writeOnlyError",
        include_str!("../helpers/writeOnlyError.js"),
    ),
];
